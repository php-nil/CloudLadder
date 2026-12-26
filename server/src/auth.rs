//! 账号/权限模型（dufs 继承层）：`AccessControl` 权限树、`AccessPaths`
//! 规则匹配、`AuthHandle` 热更新句柄与 dufs 文本规则的 CLI 兼容解析。
//! HTTP 认证方案原语（Basic/Digest 校验、nonce、TokengenSecret）见
//! `auth_digest.rs`；路径身份解析（符号链接/别名/大小写折叠）见 `fs_path.rs`。

use crate::auth_digest::{
    check_auth_with_timeout, derive_secret_key, get_auth_user, AuthResult, TokengenSecret,
};
use crate::fs_path::{
    could_alias, fs_folds_case, is_symlink_entry, path_identity, resolve_target_rel, ResolvedTarget,
};
use crate::{
    server::Server,
    store::{AuthAccount, Store},
    utils::{
        contains_ntfs_stream_syntax, is_valid_new_component, name_collision_key, names_conflict,
        unix_now, uses_windows_short_name,
    },
};

use anyhow::{anyhow, bail, Result};
use ed25519_dalek::{ed25519::signature::Signer, Signature};
use headers::HeaderValue;
use hyper::Method;
use indexmap::IndexMap;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Upper bound on the depth of an auth rule path. The permission tree is built
/// and traversed recursively, so an absurdly deep rule would otherwise risk a
/// stack overflow (which aborts the process under `panic = "abort"`).
const MAX_ACCESS_PATH_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub struct AccessControl {
    empty: bool,
    use_hashed_password: bool,
    users: IndexMap<String, (String, AccessPaths)>,
    anonymous: Option<AccessPaths>,
    tokengen_secret: TokengenSecret,
}

impl Default for AccessControl {
    fn default() -> Self {
        AccessControl {
            empty: true,
            use_hashed_password: false,
            users: IndexMap::new(),
            anonymous: Some(AccessPaths::new(AccessPerm::ReadWrite)),
            tokengen_secret: TokengenSecret::random(),
        }
    }
}

impl AccessControl {
    pub fn new(raw_rules: &[&str]) -> Result<Self> {
        if raw_rules.is_empty() {
            return Ok(Self::default());
        }
        let new_raw_rules = split_rules(raw_rules);
        let mut use_hashed_password = false;
        let mut annoy_paths = None;
        let mut account_paths_pairs = vec![];
        for rule in &new_raw_rules {
            let (account, paths) =
                split_account_paths(rule).ok_or_else(|| anyhow!("Invalid auth `{rule}`"))?;
            if account.is_empty() {
                if annoy_paths.is_some() {
                    bail!("Invalid auth, no duplicate anonymous rules");
                }
                annoy_paths = Some(paths)
            } else if let Some((user, pass)) = account.split_once(':') {
                if user.is_empty() || pass.is_empty() {
                    bail!("Invalid auth `{rule}`");
                }
                account_paths_pairs.push((user, pass, paths));
            }
        }
        let mut anonymous = None;
        if let Some(paths) = annoy_paths {
            let mut access_paths = AccessPaths::default();
            access_paths
                .merge(paths)
                .ok_or_else(|| anyhow!("Invalid auth value `@{paths}"))?;
            if access_paths.has_conflicting_names() {
                bail!("Ambiguous auth paths `@{paths}`: names may alias on some filesystems");
            }
            anonymous = Some(access_paths);
        }
        let mut users = IndexMap::new();
        for (user, pass, paths) in account_paths_pairs.into_iter() {
            let mut access_paths = AccessPaths::default();
            access_paths
                .merge(paths)
                .ok_or_else(|| anyhow!("Invalid auth value `{user}:{pass}@{paths}"))?;
            if let Some(anon_ap) = &anonymous {
                let orig_user = access_paths.clone();
                access_paths.absorb_anon(
                    anon_ap,
                    &orig_user,
                    AccessPerm::IndexOnly,
                    AccessPerm::IndexOnly,
                );
            }
            if access_paths.has_conflicting_names() {
                bail!("Ambiguous auth paths for `{user}`: names may alias on some filesystems");
            }
            if pass.starts_with("$6$") {
                use_hashed_password = true;
            }
            users.insert(user.to_string(), (pass.to_string(), access_paths));
        }

        Ok(Self {
            empty: false,
            use_hashed_password,
            users,
            anonymous,
            tokengen_secret: TokengenSecret::random(),
        })
    }

    /// 从结构化账号条目构建鉴权（SQLite 账号直连，不经 `--auth` 文本规则解析）。
    /// `--auth` 文本解析仍由 [`Self::new`] 承担（CLI 兼容）。
    /// 与 `new(&[])` 一致：没有任何账号条目时视为未启用鉴权；其余情况不启用匿名访问。
    pub fn from_accounts(accounts: &[AuthAccount]) -> Result<Self> {
        if accounts.is_empty() {
            return Ok(Self::default());
        }
        let mut use_hashed_password = false;
        let mut users: IndexMap<String, (String, AccessPaths)> = IndexMap::new();
        for acc in accounts {
            if acc.username.is_empty() || acc.password_hash.is_empty() {
                bail!("Invalid auth account `{}`", acc.username);
            }
            if users.contains_key(&acc.username) {
                bail!("Duplicate auth account `{}`", acc.username);
            }
            let mut access_paths = AccessPaths::default();
            for p in &acc.perms {
                let perm = match p.perm.as_str() {
                    "ro" => AccessPerm::ReadOnly,
                    "rw" => AccessPerm::ReadWrite,
                    other => bail!("Invalid auth perm `{other}` for `{}`", acc.username),
                };
                if access_paths.add_rule(&p.path, perm).is_none() {
                    bail!("Invalid auth path `{}` for `{}`", p.path, acc.username);
                }
            }
            if access_paths.has_conflicting_names() {
                bail!(
                    "Ambiguous auth paths for `{}`: names may alias on some filesystems",
                    acc.username
                );
            }
            if acc.password_hash.starts_with("$6$") {
                use_hashed_password = true;
            }
            users.insert(
                acc.username.clone(),
                (acc.password_hash.clone(), access_paths),
            );
        }
        Ok(Self {
            empty: false,
            use_hashed_password,
            users,
            anonymous: None,
            tokengen_secret: TokengenSecret::random(),
        })
    }

    /// Configure the secret used to sign share tokens. When not configured,
    /// each `AccessControl` instance starts with a random secret.
    pub fn set_tokengen_secret(&mut self, secret: &str) -> Result<()> {
        if secret.trim().is_empty() {
            bail!("Invalid tokengen-secret, must not be empty");
        }
        self.tokengen_secret = TokengenSecret::from_str(secret);
        Ok(())
    }

    /// Whether any access rule is configured, including anonymous-only rules.
    pub fn has_rules(&self) -> bool {
        !self.empty
    }

    /// Returns the guarded `(user, access_paths, via_token, stale)`. `via_token`
    /// is true only when the identity was established by a share token rather
    /// than primary credentials or anonymous access. `stale` is true when the
    /// credentials were valid but the Digest nonce has expired, so the caller
    /// should answer with a `stale=true` challenge instead of a plain 401.
    /// `request_target` is the raw request target from the request line (path
    /// and query), used to bind Digest credentials to the request they were
    /// computed for. `root` is the served directory, used to resolve filesystem
    /// aliases of configured names.
    #[allow(clippy::too_many_arguments)]
    pub async fn guard(
        &self,
        path: &str,
        method: &Method,
        request_target: &str,
        authorization: Option<&HeaderValue>,
        token: Option<&String>,
        guard_options: bool,
        root: &Path,
        digest_auth_timeout: Duration,
    ) -> (Option<String>, Option<AccessPaths>, bool, bool) {
        if self.empty {
            return (
                None,
                Some(AccessPaths::new(AccessPerm::ReadWrite)),
                false,
                false,
            );
        }

        if method == Method::GET || method == Method::HEAD {
            if let Some(token) = token {
                if let Ok((user, ap)) = self.verify_token(token, path) {
                    return (
                        Some(user),
                        self.guard_with_target(ap, path, method, root).await,
                        true,
                        false,
                    );
                }
            }
        }

        if let Some(authorization) = authorization {
            if let Some(user) = get_auth_user(authorization) {
                if let Some((pass, ap)) = self.users.get(&user) {
                    match check_auth_with_timeout(
                        authorization,
                        method.as_str(),
                        request_target,
                        &user,
                        pass,
                        digest_auth_timeout,
                    ) {
                        AuthResult::Valid => {
                            if method == Method::OPTIONS {
                                return (
                                    Some(user),
                                    Some(AccessPaths::new(AccessPerm::ReadOnly)),
                                    false,
                                    false,
                                );
                            }
                            return (
                                Some(user),
                                self.guard_with_target(ap, path, method, root).await,
                                false,
                                false,
                            );
                        }
                        AuthResult::Stale => return (None, None, false, true),
                        AuthResult::Invalid => {}
                    }
                }
            }

            return (None, None, false, false);
        }

        if !guard_options && method == Method::OPTIONS {
            return (
                None,
                Some(AccessPaths::new(AccessPerm::ReadOnly)),
                false,
                false,
            );
        }

        if let Some(ap) = self.anonymous.as_ref() {
            return (
                None,
                self.guard_with_target(ap, path, method, root).await,
                false,
                false,
            );
        }

        (None, None, false, false)
    }

    /// Authenticate a request that has already been resolved to `user` by an outer
    /// layer (e.g. a web session cookie or a bearer token), returning the guarded
    /// access paths for `(path, method)`.
    pub async fn access_for_user(
        &self,
        user: &str,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> Option<AccessPaths> {
        self.access_for_user_impl(user, path, method, root).await
    }

    async fn access_for_user_impl(
        &self,
        user: &str,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> Option<AccessPaths> {
        if self.empty {
            return Some(AccessPaths::new(AccessPerm::ReadWrite));
        }
        let (_, ap) = self.users.get(user)?;
        if method == Method::OPTIONS {
            return Some(AccessPaths::new(AccessPerm::ReadOnly));
        }
        self.guard_with_target(ap, path, method, root).await
    }

    /// Resolve `path` against `access_paths` for `method`, and require the same
    /// principal to be authorized for the canonical target as well.
    ///
    /// A request path and the object it resolves to can differ when the path
    /// contains a symbolic link. Authorizing only the request path would let a
    /// link inside a granted directory act as a grant for its target, so the
    /// effective permission is the stricter of the two paths.
    ///
    /// The target check only applies inside the served root. Content outside
    /// the root has no path rules and keeps being governed by `--external-symlinks`
    /// and the requested path's permission. Targets that cannot be resolved are
    /// denied.
    async fn guard_with_target(
        &self,
        access_paths: &AccessPaths,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> Option<AccessPaths> {
        let target = access_paths.guard(path, method, Some(root)).await?;
        if self.empty || matches!(method.as_str(), "CHECKAUTH" | "LOGOUT") {
            return Some(target);
        }
        match resolve_target_rel(path, root).await {
            ResolvedTarget::Inside(resolved) => {
                if resolved != path.trim_matches('/') {
                    let target_node = access_paths.guard(&resolved, method, Some(root)).await?;
                    // `DELETE` and `MOVE` act on a whole directory. A symlink
                    // parent can make the request path look unrestricted while
                    // the real target contains a stricter rule, so recursive
                    // methods must also inspect the resolved target's subtree.
                    // A symlink as the final component is only the link entry
                    // itself, not its target subtree.
                    if is_recursive_write(method)
                        && !is_symlink_entry(path, root).await
                        && target_node.has_stricter_descendant(AccessPerm::ReadWrite)
                    {
                        return None;
                    }
                }
            }
            ResolvedTarget::Outside => {}
            ResolvedTarget::Unresolved => return None,
        }
        Some(target)
    }

    /// Whether `user` may perform `method` on `path`, including the canonical
    /// target of a symbolic link when that target is inside the served root.
    pub async fn can_access(
        &self,
        user: Option<&str>,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> bool {
        if self.empty {
            return true;
        }
        let access_paths = match user {
            Some(user) => match self.users.get(user) {
                Some((_, access_paths)) => access_paths,
                None => return false,
            },
            None => match self.anonymous.as_ref() {
                Some(access_paths) => access_paths,
                None => return false,
            },
        };
        self.guard_with_target(access_paths, path, method, root)
            .await
            .is_some()
    }

    /// Whether `user` may perform `method` on the regular file at `path`,
    /// including the canonical target of a symbolic link when that target is
    /// inside the served root.
    ///
    /// Unlike [`Self::can_access`], an index-only node is rejected: it grants
    /// traversal through intermediate path components, not permission to read
    /// or otherwise operate on a regular file that happens to have that name.
    pub async fn can_access_file(
        &self,
        user: Option<&str>,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> bool {
        if self.empty {
            return true;
        }
        let access_paths = match user {
            Some(user) => match self.users.get(user) {
                Some((_, access_paths)) => access_paths,
                None => return false,
            },
            None => match self.anonymous.as_ref() {
                Some(access_paths) => access_paths,
                None => return false,
            },
        };
        self.guard_with_target(access_paths, path, method, root)
            .await
            .is_some_and(|access_paths| !access_paths.perm().indexonly())
    }

    pub fn generate_token(
        &self,
        path: &str,
        user: &str,
        token_expiration: Duration,
    ) -> Result<String> {
        let (pass, _) = self
            .users
            .get(user)
            .ok_or_else(|| anyhow!("Not found user '{user}'"))?;
        let expires_in = u64::try_from(token_expiration.as_millis()).unwrap_or(u64::MAX);
        let exp = (unix_now().as_millis() as u64).saturating_add(expires_in);
        let message = format!("{path}:{exp}");
        let signing_key = derive_secret_key(&self.tokengen_secret, user, pass);
        let sig = signing_key.sign(message.as_bytes()).to_bytes();

        let mut raw = Vec::with_capacity(64 + 8 + user.len());
        raw.extend_from_slice(&sig);
        raw.extend_from_slice(&exp.to_be_bytes());
        raw.extend_from_slice(user.as_bytes());

        Ok(hex::encode(raw))
    }

    fn verify_token<'a>(&'a self, token: &str, path: &str) -> Result<(String, &'a AccessPaths)> {
        let raw = hex::decode(token)?;

        if raw.len() < 72 {
            bail!("Invalid token");
        }

        let sig_bytes = &raw[..64];
        let exp_bytes = &raw[64..72];
        let user_bytes = &raw[72..];

        let exp = u64::from_be_bytes(exp_bytes.try_into()?);
        if unix_now().as_millis() as u64 > exp {
            bail!("Token expired");
        }

        let user = std::str::from_utf8(user_bytes)?;
        let (pass, ap) = self
            .users
            .get(user)
            .ok_or_else(|| anyhow!("Not found user '{user}'"))?;

        let sig = Signature::from_bytes(&<[u8; 64]>::try_from(sig_bytes)?);

        let message = format!("{path}:{exp}");
        derive_secret_key(&self.tokengen_secret, user, pass).verify(message.as_bytes(), &sig)?;
        Ok((user.to_string(), ap))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AccessPaths {
    perm: AccessPerm,
    children: IndexMap<String, AccessPaths>,
}

impl AccessPaths {
    pub fn new(perm: AccessPerm) -> Self {
        Self {
            perm,
            ..Default::default()
        }
    }

    pub fn perm(&self) -> AccessPerm {
        self.perm
    }

    pub fn merge(&mut self, paths: &str) -> Option<()> {
        for item in paths.trim_matches(',').split(',') {
            let (path, perm) = match item.split_once(':') {
                None => (item, AccessPerm::ReadOnly),
                Some((path, "ro")) => (path, AccessPerm::ReadOnly),
                Some((path, "rw")) => (path, AccessPerm::ReadWrite),
                _ => return None,
            };
            self.add_rule(path, perm)?;
        }
        Some(())
    }

    /// 直接添加一条规则（结构化鉴权构造使用），校验与文本 `merge` 相同。
    fn add_rule(&mut self, path: &str, perm: AccessPerm) -> Option<()> {
        let trimmed = path.trim_matches('/');
        if !trimmed.is_empty() && trimmed.split('/').count() > MAX_ACCESS_PATH_DEPTH {
            return None;
        }
        if !is_valid_access_path(trimmed) {
            return None;
        }
        self.try_add(path, perm).ok()
    }

    /// Whether two sibling rule names could refer to the same entry on a
    /// case-insensitive or normalization-insensitive filesystem.
    pub fn has_conflicting_names(&self) -> bool {
        let keys: Vec<&String> = self.children.keys().collect();
        for (i, a) in keys.iter().enumerate() {
            for b in keys.iter().skip(i + 1) {
                if names_conflict(a, b) {
                    return true;
                }
            }
        }
        self.children
            .values()
            .any(|child| child.has_conflicting_names())
    }

    /// Guard `path` for `method` and return the resolved permission subtree.
    ///
    /// The result keeps the configured children of the matched node (instead of
    /// only its permission) so recursive operations can call
    /// [`Self::has_stricter_descendant`] to find rules the request path alone
    /// does not reveal.
    pub async fn guard(&self, path: &str, method: &Method, root: Option<&Path>) -> Option<Self> {
        // NTFS alternate data stream paths are aliases of the base entry and
        // must not bypass its rule. Reject them even when the caller supplies
        // a path that did not come through the HTTP path resolver, such as a
        // resolved symlink target.
        if contains_ntfs_stream_syntax(path) {
            return None;
        }
        if let Some(root) = root {
            if uses_windows_short_name(root, path).await {
                return None;
            }
        }
        let target = match self.resolve(path, root).await {
            Ok((node, perm)) => {
                let mut target = node.clone();
                // An index-only node has no permission of its own; its
                // effective permission is the one inherited from its parent.
                if !perm.indexonly() {
                    target.perm = perm;
                }
                target
            }
            Err(perm) => {
                if perm.indexonly() {
                    return None;
                }
                AccessPaths::new(perm)
            }
        };
        if !is_readonly_method(method) && !target.perm().readwrite() {
            return None;
        }
        Some(target)
    }

    #[cfg(test)]
    fn add(&mut self, path: &str, perm: AccessPerm) {
        let _ = self.try_add(path, perm);
    }

    fn try_add(&mut self, path: &str, perm: AccessPerm) -> Result<(), ()> {
        let path = path.trim_matches('/');
        if path.is_empty() {
            if self.perm != AccessPerm::IndexOnly && self.perm != perm {
                return Err(());
            }
            self.perm = perm;
            return Ok(());
        }
        let parts: Vec<&str> = path.split('/').collect();
        self.try_add_impl(&parts, perm)
    }

    fn try_add_impl(&mut self, parts: &[&str], perm: AccessPerm) -> Result<(), ()> {
        if parts.is_empty() {
            if self.perm != AccessPerm::IndexOnly && self.perm != perm {
                return Err(());
            }
            self.perm = perm;
            return Ok(());
        }
        let name = parts[0];
        if name.is_empty() || name == "." || name == ".." {
            return Err(());
        }
        let key = if self.children.contains_key(name) {
            name.to_string()
        } else if self
            .children
            .keys()
            .any(|key| name_collision_key(key) == name_collision_key(name))
        {
            return Err(());
        } else {
            name.to_string()
        };
        let child = self.children.entry(key).or_default();
        child.try_add_impl(&parts[1..], perm)
    }

    /// Merge anonymous `AccessPaths` into `self` (a user's paths) with "higher perm wins" semantics.
    /// `orig_user` is a snapshot of `self` before any anonymous merging begins, used so that
    /// the user's own effective perm is measured against the pre-merge state.
    fn absorb_anon(
        &mut self,
        anon: &AccessPaths,
        orig_user: &AccessPaths,
        user_inherited: AccessPerm,
        anon_inherited: AccessPerm,
    ) {
        let anon_eff = if !anon.perm.indexonly() {
            anon.perm
        } else {
            anon_inherited
        };
        let orig_user_eff = if !orig_user.perm.indexonly() {
            orig_user.perm
        } else {
            user_inherited
        };

        let combined = std::cmp::max(anon_eff, orig_user_eff);
        if !combined.indexonly() && combined > self.perm {
            self.perm = combined;
        }

        let default_ap = AccessPaths::default();
        for (name, anon_child) in &anon.children {
            let orig_user_child = orig_user.children.get(name).unwrap_or(&default_ap);
            let user_child = self.children.entry(name.clone()).or_default();
            user_child.absorb_anon(anon_child, orig_user_child, orig_user_eff, anon_eff);
        }
    }

    /// Resolve `path` against the permission tree.
    ///
    /// This drops the configured children of the matched node and is used by
    /// unit tests only; production callers use [`Self::guard`], which keeps
    /// them so recursive operations can inspect the subtree.
    ///
    /// `root` is the on-disk directory the relative `path` resolves against. It
    /// is used to recognize filesystem aliases of configured names: the backing
    /// filesystem may resolve several different spellings (case variants, ...)
    /// to the same object. Entry points reject NTFS data stream and 8.3
    /// short-name spellings on Windows outright; matching any remaining alias
    /// against the canonical rule instead of falling back to the parent
    /// permission keeps a restrictive child rule enforceable. Pass `None` for
    /// pure string matching.
    #[cfg(test)]
    pub async fn find(&self, path: &str, root: Option<&Path>) -> Option<AccessPaths> {
        match self.resolve(path, root).await {
            Ok((node, perm)) => {
                if perm.indexonly() {
                    Some(node.clone())
                } else {
                    Some(AccessPaths::new(perm))
                }
            }
            Err(perm) => {
                if perm.indexonly() {
                    None
                } else {
                    Some(AccessPaths::new(perm))
                }
            }
        }
    }

    /// Resolve `path` to its configured node and effective permission.
    ///
    /// `Ok((node, perm))` means every path component matched a configured rule
    /// (or a filesystem alias of one). `Err(perm)` means a component has no
    /// rule, so the path falls back to the inherited `perm`.
    async fn resolve<'a>(
        &'a self,
        path: &str,
        root: Option<&Path>,
    ) -> Result<(&'a AccessPaths, AccessPerm), AccessPerm> {
        self.resolve_from(path, root, &[]).await
    }

    /// Resolve `path` relative to this node with `prefix` locating it under
    /// `root` for filesystem alias matching.
    async fn resolve_from<'a>(
        &'a self,
        path: &str,
        root: Option<&Path>,
        prefix: &[&str],
    ) -> Result<(&'a AccessPaths, AccessPerm), AccessPerm> {
        let parts: Vec<&str> = path
            .trim_matches('/')
            .split('/')
            .filter(|v| !v.is_empty())
            .collect();
        let mut perm = self.perm;
        let mut paths = self;
        let mut base: Vec<&str> = prefix.to_vec();
        for name in parts {
            if !paths.perm.indexonly() {
                perm = paths.perm;
            }
            let child = match paths.children.get(name) {
                Some(child) => child,
                None => match paths.find_alias(name, &base, root).await {
                    Some(child) => child,
                    None => return Err(perm),
                },
            };
            paths = child;
            base.push(name);
        }
        if !paths.perm.indexonly() {
            perm = paths.perm;
        }
        Ok((paths, perm))
    }

    /// Whether the subtree rooted at this (guarded) path contains a rule more
    /// restrictive than `required`.
    ///
    /// [`Self::guard`] only resolves the permission of the request path itself,
    /// but deleting or moving a directory affects every descendant. Without
    /// this check an account with `:rw` on an ancestor could remove or relocate
    /// a child that is explicitly `:ro`, because the recursive filesystem
    /// operation never re-evaluates the child rule.
    pub fn has_stricter_descendant(&self, required: AccessPerm) -> bool {
        self.has_stricter_child(self.perm, required)
    }

    fn has_stricter_child(&self, inherited: AccessPerm, required: AccessPerm) -> bool {
        self.children.values().any(|child| {
            let perm = if child.perm.indexonly() {
                inherited
            } else {
                child.perm
            };
            perm < required || child.has_stricter_child(perm, required)
        })
    }

    /// Find a configured child whose name the backing filesystem resolves to
    /// the same object as `name` under `prefix` (a path relative to `root`).
    async fn find_alias<'a>(
        &'a self,
        name: &str,
        prefix: &[&str],
        root: Option<&Path>,
    ) -> Option<&'a AccessPaths> {
        let root = root?;
        if contains_ntfs_stream_syntax(name) {
            return None;
        }
        // Cheap pre-filter: without a plausible alias there is no need to touch
        // the filesystem at all, so precise requests stay on the fast path.
        if !self.children.keys().any(|key| could_alias(name, key)) {
            return None;
        }
        let name_ident = match path_identity(root, prefix, name).await {
            Some(ident) => ident,
            None => {
                // Neither the requested name nor (possibly) the configured name
                // exists yet. On a folding filesystem a newly created entry can
                // still become an alias of a configured rule, so fail closed by
                // matching the rule conservatively.
                if fs_folds_case(root) {
                    return self
                        .children
                        .iter()
                        .find(|(key, _)| names_conflict(name, key))
                        .map(|(_, child)| child);
                }
                return None;
            }
        };
        // The identity exposes the on-disk spelling of `name`, so children that
        // could not spell it can be skipped without a lookup of their own, which
        // bounds the number of lookups however many children a rule has.
        let real_name = name_ident.file_name().and_then(|v| v.to_str());
        for (key, child) in &self.children {
            if real_name.is_some_and(|real| !could_alias(real, key)) {
                continue;
            }
            if path_identity(root, prefix, key)
                .await
                .is_some_and(|v| v == name_ident)
            {
                return Some(child);
            }
        }
        None
    }

    pub fn child_names(&self) -> Vec<&String> {
        self.children.keys().collect()
    }

    pub fn entry_paths(&self, base: &Path) -> Vec<PathBuf> {
        if !self.perm().indexonly() {
            return vec![base.to_path_buf()];
        }
        let mut output = vec![];
        self.entry_paths_impl(&mut output, base);
        output
    }

    fn entry_paths_impl(&self, output: &mut Vec<PathBuf>, base: &Path) {
        for (name, child) in self.children.iter() {
            let base = base.join(name);
            if child.perm().indexonly() {
                child.entry_paths_impl(output, &base);
            } else {
                output.push(base)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum AccessPerm {
    #[default]
    IndexOnly,
    ReadOnly,
    ReadWrite,
}

impl AccessPerm {
    pub fn indexonly(&self) -> bool {
        self == &AccessPerm::IndexOnly
    }

    pub fn readwrite(&self) -> bool {
        self == &AccessPerm::ReadWrite
    }
}

fn is_valid_access_path(path: &str) -> bool {
    if path.is_empty() {
        return true;
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
        if part.contains(['\\', '\0']) {
            return false;
        }
        if cfg!(windows) && !is_valid_new_component(part) {
            return false;
        }
    }
    true
}

fn is_readonly_method(method: &Method) -> bool {
    method == Method::GET
        || method == Method::OPTIONS
        || method == Method::HEAD
        || method.as_str() == "PROPFIND"
        || method.as_str() == "CHECKAUTH"
        || method.as_str() == "LOGOUT"
}

/// Methods that operate on every descendant of the request path.
fn is_recursive_write(method: &Method) -> bool {
    method == Method::DELETE || method.as_str() == "MOVE"
}

fn split_account_paths(s: &str) -> Option<(&str, &str)> {
    let i = s.find("@/")?;
    Some((&s[0..i], &s[i + 1..]))
}

fn split_rules(rules: &[&str]) -> Vec<String> {
    let mut output = vec![];
    for rule in rules {
        let parts: Vec<&str> = rule.split('|').collect();
        let mut rules_list = vec![];
        let mut concated_part = String::new();
        for (i, part) in parts.iter().enumerate() {
            if part.contains("@/") {
                concated_part.push_str(part);
                let mut concated_part_tmp = String::new();
                std::mem::swap(&mut concated_part_tmp, &mut concated_part);
                rules_list.push(concated_part_tmp);
                continue;
            }
            concated_part.push_str(part);
            if i < parts.len() - 1 {
                concated_part.push('|');
            }
        }
        if !concated_part.is_empty() {
            rules_list.push(concated_part)
        }
        output.extend(rules_list);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_account_paths() {
        assert_eq!(
            split_account_paths("user:pass@/:rw"),
            Some(("user:pass", "/:rw"))
        );
        assert_eq!(
            split_account_paths("user:pass@@/:rw"),
            Some(("user:pass@", "/:rw"))
        );
        assert_eq!(
            split_account_paths("user:pass@1@/:rw"),
            Some(("user:pass@1", "/:rw"))
        );
    }

    #[test]
    fn test_reject_ambiguous_and_invalid_auth_paths() {
        for rule in [
            "user:pass@/:rw,/Foo:ro,/foo:rw",
            "user:pass@/:rw,/café:ro,/cafe\u{301}:rw",
            "user:pass@/:rw,/dir/../secret:ro",
            "user:pass@/:rw,/dir//secret:ro",
            "user:pass@/:rw,/dir\\secret:ro",
            "user:pass@/:rw,/dir:ro,/dir:rw",
        ] {
            assert!(AccessControl::new(&[rule]).is_err(), "{rule}");
        }
        assert!(AccessControl::new(&["user:pass@/:rw,/dir:ro,/dir/sub:rw"]).is_ok());
    }

    #[test]
    fn test_from_accounts_matches_text_rules() {
        use crate::store::PermInfo;
        let accounts = vec![
            AuthAccount {
                username: "alice".into(),
                password_hash: "$6$hash".into(),
                perms: vec![
                    PermInfo { path: "/".into(), perm: "rw".into() },
                    PermInfo { path: "/team".into(), perm: "ro".into() },
                    PermInfo { path: "/team/docs".into(), perm: "rw".into() },
                ],
            },
            AuthAccount {
                username: "admin".into(),
                password_hash: "plain".into(),
                perms: vec![PermInfo { path: "/".into(), perm: "rw".into() }],
            },
        ];
        let structured = AccessControl::from_accounts(&accounts).unwrap();
        let text = AccessControl::new(&[
            "alice:$6$hash@/:rw,/team:ro,/team/docs:rw",
            "admin:plain@/:rw",
        ])
        .unwrap();
        assert_eq!(structured.empty, text.empty);
        assert_eq!(structured.use_hashed_password, text.use_hashed_password);
        assert_eq!(structured.users, text.users);
        assert_eq!(structured.anonymous, text.anonymous);

        // 空输入行为与 new(&[]) 一致（未启用鉴权）
        let empty = AccessControl::from_accounts(&[]).unwrap();
        assert!(empty.empty);
        assert!(empty.anonymous.is_some());

        // 非法路径被拒
        let bad = AccessControl::from_accounts(&[AuthAccount {
            username: "u".into(),
            password_hash: "p".into(),
            perms: vec![PermInfo { path: "/a/../b".into(), perm: "ro".into() }],
        }]);
        assert!(bad.is_err());
    }

    #[test]
    fn test_tokengen_secret() {
        let mut auth = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        auth.set_tokengen_secret("instance-secret").unwrap();
        let token = auth
            .generate_token("index.html", "user", Duration::from_secs(60))
            .unwrap();
        assert!(auth.verify_token(&token, "index.html").is_ok());
        assert!(auth.verify_token(&token, "other.html").is_err());

        let mut same = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        same.set_tokengen_secret("instance-secret").unwrap();
        assert!(same.verify_token(&token, "index.html").is_ok());

        let mut different = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        different.set_tokengen_secret("another-secret").unwrap();
        assert!(different.verify_token(&token, "index.html").is_err());

        let mut changed_password = AccessControl::new(&["user:newpass@/:rw"]).unwrap();
        changed_password
            .set_tokengen_secret("instance-secret")
            .unwrap();
        assert!(changed_password.verify_token(&token, "index.html").is_err());
    }

    #[test]
    fn test_tokengen_secret_default_is_random() {
        let a = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        let b = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        let token = a
            .generate_token("index.html", "user", Duration::from_secs(60))
            .unwrap();
        assert!(a.verify_token(&token, "index.html").is_ok());
        assert!(b.verify_token(&token, "index.html").is_err());
    }

    #[test]
    fn test_tokengen_secret_rejects_empty() {
        let mut auth = AccessControl::new(&["user:pass@/:rw"]).unwrap();
        assert!(auth.set_tokengen_secret("").is_err());
        assert!(auth.set_tokengen_secret("   ").is_err());
    }

    #[test]
    fn smb_credentials_lookup_and_epoch() {
        let ac = AccessControl::default();
        let h = AuthHandle::with_smb(ac.clone(), vec![("Alice".into(), [7u8; 16])]);
        let c = h.smb_lookup("alice").expect("用户名大小写不敏感");
        assert_eq!(c.username, "Alice");
        assert_eq!(c.nt_hash, [7u8; 16]);
        assert!(h.smb_lookup("bob").is_none());
        let epoch = h.smb_epoch();
        // 凭据集合未变化（同一用户名与 NT hash）：epoch 保持不变
        h.store_all(ac.clone(), vec![("Alice".into(), [7u8; 16])]);
        assert_eq!(h.smb_epoch(), epoch);
        // 凭据变化（改密）：epoch 递增，旧 SMB 会话随之失效
        h.store_all(ac, vec![("alice".into(), [8u8; 16])]);
        assert!(h.smb_epoch() > epoch);
        assert_eq!(h.smb_lookup("ALICE").unwrap().nt_hash, [8u8; 16]);
    }

    #[test]
    fn test_compact_split_rules() {
        assert_eq!(
            split_rules(&["user1:pass1@/:rw|user2:pass2@/:rw"]),
            ["user1:pass1@/:rw", "user2:pass2@/:rw"]
        );
        assert_eq!(
            split_rules(&["user1:pa|ss1@/:rw|user2:pa|ss2@/:rw"]),
            ["user1:pa|ss1@/:rw", "user2:pa|ss2@/:rw"]
        );
        assert_eq!(
            split_rules(&["user1:pa|ss1@/:rw|@/"]),
            ["user1:pa|ss1@/:rw", "@/"]
        );
    }

    #[tokio::test]
    async fn test_access_paths() {
        let mut paths = AccessPaths::default();
        paths.add("/dir1", AccessPerm::ReadWrite);
        paths.add("/dir2/dir21", AccessPerm::ReadWrite);
        paths.add("/dir2/dir21/dir211", AccessPerm::ReadOnly);
        paths.add("/dir2/dir22", AccessPerm::ReadOnly);
        paths.add("/dir2/dir22/dir221", AccessPerm::ReadWrite);
        paths.add("/dir2/dir23/dir231", AccessPerm::ReadWrite);
        assert_eq!(
            paths.entry_paths(Path::new("/tmp")),
            [
                "/tmp/dir1",
                "/tmp/dir2/dir21",
                "/tmp/dir2/dir22",
                "/tmp/dir2/dir23/dir231",
            ]
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
        );
        assert_eq!(
            paths
                .find("dir2", None)
                .await
                .map(|v| v.entry_paths(Path::new("/tmp/dir2"))),
            Some(
                [
                    "/tmp/dir2/dir21",
                    "/tmp/dir2/dir22",
                    "/tmp/dir2/dir23/dir231"
                ]
                .iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>()
            )
        );
        assert_eq!(
            paths.find("dir1/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        );
        assert_eq!(
            paths.find("dir2/dir21/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        );
        assert_eq!(
            paths.find("dir2/dir21/dir211/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadOnly))
        );
        assert_eq!(
            paths.find("dir2/dir22/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadOnly))
        );
        assert_eq!(
            paths.find("dir2/dir22/dir221/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        );
        assert_eq!(paths.find("dir2/dir23/file", None).await, None);
        assert_eq!(
            paths.find("dir2/dir23//dir231/file", None).await,
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        );
    }

    #[tokio::test]
    async fn test_has_stricter_descendant() {
        let mut paths = AccessPaths::default();
        paths.add("/", AccessPerm::ReadWrite);
        paths.add("/dir1", AccessPerm::ReadWrite);
        paths.add("/dir1/protected", AccessPerm::ReadOnly);
        paths.add("/dir1/open", AccessPerm::ReadWrite);
        paths.add("/dir2/deep/protected", AccessPerm::ReadOnly);

        let guarded = paths.guard("", &Method::DELETE, None).await.unwrap();
        // A stricter rule below a writable path must be found.
        assert!(guarded.has_stricter_descendant(AccessPerm::ReadWrite));

        let guarded = paths.guard("dir1", &Method::DELETE, None).await.unwrap();
        assert!(guarded.has_stricter_descendant(AccessPerm::ReadWrite));

        // Intermediate index-only nodes inherit the writable permission.
        let guarded = paths.guard("dir2", &Method::DELETE, None).await.unwrap();
        assert!(guarded.has_stricter_descendant(AccessPerm::ReadWrite));

        // Nothing stricter below a fully writable path.
        let guarded = paths
            .guard("dir1/open", &Method::DELETE, None)
            .await
            .unwrap();
        assert!(!guarded.has_stricter_descendant(AccessPerm::ReadWrite));

        // A path without configured rules has nothing to protect.
        let guarded = paths.guard("unknown", &Method::DELETE, None).await.unwrap();
        assert!(!guarded.has_stricter_descendant(AccessPerm::ReadWrite));

        // Read-only requests are not affected by read-only descendants.
        let guarded = paths.guard("dir1", &Method::GET, None).await.unwrap();
        assert!(!guarded.has_stricter_descendant(AccessPerm::ReadOnly));
    }

    #[tokio::test]
    async fn test_find_alias() {
        use assert_fs::prelude::*;
        let dir = assert_fs::TempDir::new().unwrap();
        dir.child("dir1/test.txt").write_str("x").unwrap();
        dir.child("dir1/other.txt").write_str("x").unwrap();
        dir.child("Protected/file.txt").write_str("x").unwrap();

        let mut paths = AccessPaths::default();
        paths.add("/", AccessPerm::ReadWrite);
        paths.add("/dir1/test.txt", AccessPerm::ReadOnly);
        paths.add("/Protected", AccessPerm::ReadOnly);

        let root = Some(dir.path());
        // exact spellings
        assert_eq!(
            paths.find("dir1/test.txt", root).await,
            Some(AccessPaths::new(AccessPerm::ReadOnly))
        );
        // an unrelated sibling still inherits the parent permission
        assert_eq!(
            paths.find("dir1/other.txt", root).await,
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        );

        // an alias of a configured name resolves to the configured rule when the
        // backing filesystem itself folds the names together
        let folds_case = dir.path().join("DIR1").is_dir();
        let protected = if folds_case {
            Some(AccessPaths::new(AccessPerm::ReadOnly))
        } else {
            Some(AccessPaths::new(AccessPerm::ReadWrite))
        };
        assert_eq!(paths.find("dir1/TEST.TXT", root).await, protected);
        assert_eq!(paths.find("DIR1/test.txt", root).await, protected);
        assert_eq!(paths.find("PROTECTED/file.txt", root).await, protected);
    }

    #[tokio::test]
    async fn test_guard_rejects_ntfs_stream_paths_on_windows() {
        let mut paths = AccessPaths::default();
        paths.add("/", AccessPerm::ReadWrite);
        paths.add("/dir1/test.txt", AccessPerm::ReadOnly);

        for path in [
            "dir1/test.txt:seedstream",
            "dir1/test.txt:stream:$DATA",
            "dir1/test.txt::$DATA",
            "dir1/TEST.TXT:stream",
        ] {
            let guarded = paths.guard(path, &Method::PUT, None).await;
            if cfg!(windows) {
                assert!(guarded.is_none(), "stream path `{path}` was allowed");
            } else {
                assert!(
                    guarded.is_some(),
                    "colon is a valid Unix file name character"
                );
            }
        }
    }

}


/// 由 SQLite 账号/权限生成 dufs `AccessControl`（结构化直连，不经文本规则）。
pub fn build_access_control(store: &Store, secret: &str) -> Result<AccessControl> {
    let accounts = store.auth_accounts()?;
    let mut ac = AccessControl::from_accounts(&accounts)?;
    ac.set_tokengen_secret(secret)?;
    Ok(ac)
}

/// 由 SQLite 构建完整鉴权句柄（权限树 + SMB 凭据快照）。
pub fn build_auth_handle(store: &Store, secret: &str) -> Result<AuthHandle> {
    let ac = build_access_control(store, secret)?;
    let smb_rows = store.smb_credentials()?;
    Ok(AuthHandle::with_smb(ac, smb_rows))
}

/// 账号/权限/密码变更后重建规则与 SMB 凭据并原子替换（热更新，无需重启）。
/// 全量账号/权限读取在 blocking 线程池执行，不占用 tokio worker。
pub async fn refresh_auth(server: &Server) -> Result<()> {
    let secret = server
        .store
        .blocking(|s| s.get_meta("tokengen_secret"))
        .await
        .unwrap_or_default();
    let store = server.store.clone();
    let (ac, smb_rows) = store
        .blocking(
            move |s| -> Result<(AccessControl, Vec<(String, [u8; 16])>)> {
                let ac = build_access_control(&s, &secret)?;
                let smb_rows = s.smb_credentials()?;
                Ok((ac, smb_rows))
            },
        )
        .await?;
    server.args.auth.store_all(ac, smb_rows);
    Ok(())
}

/// SMB 登录凭据（规范化用户名 + NT hash），由服务端用户密码同明文生成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbCredential {
    pub username: String,
    pub nt_hash: [u8; 16],
}

/// SMB 凭据快照：随 `refresh_auth` 整体替换；凭据集合变化时递增 `epoch`，使旧 SMB 会话失效。
#[derive(Debug, Clone, Default)]
pub struct SmbCredentials {
    epoch: u64,
    by_user: HashMap<String, SmbCredential>,
}

impl SmbCredentials {
    fn map_from(rows: Vec<(String, [u8; 16])>) -> HashMap<String, SmbCredential> {
        rows.into_iter()
            .map(|(username, nt_hash)| {
                (
                    username.to_ascii_lowercase(),
                    SmbCredential { username, nt_hash },
                )
            })
            .collect()
    }

    fn lookup(&self, user: &str) -> Option<&SmbCredential> {
        self.by_user.get(&user.to_ascii_lowercase())
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

/// 动态鉴权句柄：底层 AccessControl 与 SMB 凭据快照可在运行时整体替换（账号/权限/密码变更后重建）。
#[derive(Debug, Clone)]
pub struct AuthHandle {
    access: Arc<arc_swap::ArcSwap<AccessControl>>,
    smb: Arc<arc_swap::ArcSwap<SmbCredentials>>,
}

impl Default for AuthHandle {
    fn default() -> Self {
        Self::new(AccessControl::default())
    }
}

impl PartialEq for AuthHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.access.load_full(), &other.access.load_full())
            || *self.get() == *other.get()
    }
}

impl AuthHandle {
    pub fn new(ac: AccessControl) -> Self {
        Self {
            access: Arc::new(arc_swap::ArcSwap::from_pointee(ac)),
            smb: Arc::new(arc_swap::ArcSwap::from_pointee(SmbCredentials::default())),
        }
    }

    pub fn with_smb(ac: AccessControl, smb_rows: Vec<(String, [u8; 16])>) -> Self {
        let by_user = SmbCredentials::map_from(smb_rows);
        let epoch = if by_user.is_empty() { 0 } else { 1 };
        Self {
            access: Arc::new(arc_swap::ArcSwap::from_pointee(ac)),
            smb: Arc::new(arc_swap::ArcSwap::from_pointee(SmbCredentials { epoch, by_user })),
        }
    }

    pub fn get(&self) -> Arc<AccessControl> {
        self.access.load_full()
    }

    pub fn store(&self, ac: AccessControl) {
        self.access.store(Arc::new(ac));
    }

    /// 同时替换权限树与 SMB 凭据快照；凭据集合未变化时保持 epoch，避免误伤已建立的 SMB 会话。
    pub fn store_all(&self, ac: AccessControl, smb_rows: Vec<(String, [u8; 16])>) {
        self.access.store(Arc::new(ac));
        let new_map = SmbCredentials::map_from(smb_rows);
        let old = self.smb.load();
        if old.by_user != new_map {
            let epoch = old.epoch.wrapping_add(1);
            self.smb
                .store(Arc::new(SmbCredentials { epoch, by_user: new_map }));
        }
    }

    /// 按用户名（大小写不敏感）查询 SMB 凭据；返回规范化用户名与 NT hash。
    pub fn smb_lookup(&self, user: &str) -> Option<SmbCredential> {
        self.smb.load().lookup(user).cloned()
    }

    pub fn smb_epoch(&self) -> u64 {
        self.smb.load().epoch()
    }

    pub fn has_rules(&self) -> bool {
        self.get().has_rules()
    }

    pub fn set_tokengen_secret(&mut self, secret: &str) -> Result<()> {
        let mut ac = (*self.get()).clone();
        ac.set_tokengen_secret(secret)?;
        self.store(ac);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn guard(
        &self,
        path: &str,
        method: &Method,
        request_target: &str,
        authorization: Option<&HeaderValue>,
        token: Option<&String>,
        guard_options: bool,
        root: &Path,
        digest_auth_timeout: Duration,
    ) -> (Option<String>, Option<AccessPaths>, bool, bool) {
        let ac = self.get();
        ac.guard(
            path,
            method,
            request_target,
            authorization,
            token,
            guard_options,
            root,
            digest_auth_timeout,
        )
        .await
    }

    pub async fn access_for_user(
        &self,
        user: &str,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> Option<AccessPaths> {
        self.get().access_for_user(user, path, method, root).await
    }

    pub async fn can_access(&self, user: Option<&str>, path: &str, method: &Method, root: &Path) -> bool {
        self.get().can_access(user, path, method, root).await
    }

    pub async fn can_access_file(
        &self,
        user: Option<&str>,
        path: &str,
        method: &Method,
        root: &Path,
    ) -> bool {
        self.get().can_access_file(user, path, method, root).await
    }

    pub fn use_hashed_password(&self) -> bool {
        self.get().use_hashed_password
    }

    pub fn generate_token(&self, path: &str, user: &str, token_expiration: Duration) -> Result<String> {
        self.get().generate_token(path, user, token_expiration)
    }
}
