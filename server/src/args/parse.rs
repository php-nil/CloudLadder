use anyhow::{bail, Context, Result};
use clap::ArgMatches;
use std::env;
use std::path::{Path, PathBuf};

use crate::auth::{AccessControl, AuthHandle};
use crate::utils::encode_uri;

use super::config::{
    check_legacy_advanced_keys, check_removed_keys, check_toml_config, default_config_path,
    ConfigPresence,
};
use super::settings::apply_setting;
use super::{Args, BindAddr, Compress};

impl Args {
    /// Parse command-line arguments.
    ///
    /// If a parsing error occurred, exit the process and print out informative
    /// error message to user.
    pub fn parse(matches: ArgMatches) -> Result<Args> {
        let mut args = Self::default();

        // Configuration file priority: explicit `-c/--config` (or DUFS_CONFIG)
        // > `config.toml` next to the executable (auto-discovered).
        let config_path = matches
            .get_one::<PathBuf>("config")
            .cloned()
            .or_else(default_config_path);
        if let Some(config_path) = config_path {
            args = Self::load_config(&config_path)?;
            args.config_path = Some(config_path);
        }

        if let Some(path) = matches.get_one::<PathBuf>("serve-path") {
            args.serve_path.clone_from(path)
        }

        args.serve_path = Self::sanitize_path(args.serve_path)?;

        if let Some(port) = matches.get_one::<u16>("port") {
            args.port = *port
        }

        if let Some(addrs) = matches.get_many::<String>("bind") {
            let addrs: Vec<_> = addrs.map(|v| v.as_str()).collect();
            args.addrs = BindAddr::parse_addrs(&addrs)?;
        }

        args.path_is_file = args.serve_path.metadata()?.is_file();
        if let Some(path_prefix) = matches.get_one::<String>("path-prefix") {
            args.path_prefix.clone_from(path_prefix)
        }
        args.path_prefix = args.path_prefix.trim_matches('/').to_string();

        args.uri_prefix = if args.path_prefix.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}/", encode_uri(&args.path_prefix))
        };

        if let Some(hidden) = matches.get_many::<String>("hidden") {
            args.hidden = hidden.cloned().collect();
        } else {
            let mut hidden = vec![];
            std::mem::swap(&mut args.hidden, &mut hidden);
            args.hidden = hidden
                .into_iter()
                .flat_map(|v| v.split(',').map(|v| v.to_string()).collect::<Vec<String>>())
                .collect();
        }

        if !args.enable_cors {
            args.enable_cors = matches.get_flag("enable-cors");
        }

        if let Some(rules) = matches.get_many::<String>("auth") {
            let rules: Vec<_> = rules.map(|v| v.as_str()).collect();
            args.auth = AuthHandle::new(AccessControl::new(&rules)?);
        }

        if let Some(db) = matches.get_one::<PathBuf>("db") {
            args.db_path = Some(db.clone());
        }
        if let Some(dir) = matches.get_one::<PathBuf>("data-dir") {
            args.data_dir = Some(dir.clone());
        }
        if let Some(pw) = matches.get_one::<String>("admin-password") {
            args.admin_password = Some(pw.clone());
        }

        if let Some(secret) = matches.get_one::<String>("tokengen-secret") {
            args.tokengen_secret = Some(secret.clone());
        }
        if let Some(secret) = args.tokengen_secret.as_deref() {
            args.auth.set_tokengen_secret(secret)?;
        }

        if !args.allow_all {
            args.allow_all = matches.get_flag("allow-all");
        }

        let allow_all = args.allow_all;

        if !args.allow_upload {
            args.allow_upload = allow_all || matches.get_flag("allow-upload");
        }
        if !args.allow_delete {
            args.allow_delete = allow_all || matches.get_flag("allow-delete");
        }
        if !args.external_symlinks {
            args.external_symlinks = matches.get_flag("external-symlinks");
        }
        if !args.allow_hash {
            args.allow_hash = allow_all || matches.get_flag("allow-hash");
        }
        if !args.allow_archive {
            args.allow_archive = allow_all || matches.get_flag("allow-archive");
        }
        if let Some(log_format) = matches.get_one::<String>("log-format") {
            args.http_logger = log_format.parse()?;
        }

        if let Some(log_file) = matches.get_one::<PathBuf>("log-file") {
            args.log_file = Some(log_file.clone());
        }

        if let Some(compress) = matches.get_one::<Compress>("compress") {
            args.compress = *compress;
        }

        #[cfg(feature = "tls")]
        {
            if let Some(tls_cert) = matches.get_one::<PathBuf>("tls-cert") {
                args.tls_cert = Some(tls_cert.clone())
            }

            if let Some(tls_key) = matches.get_one::<PathBuf>("tls-key") {
                args.tls_key = Some(tls_key.clone())
            }

            match (&args.tls_cert, &args.tls_key) {
                (Some(_), Some(_)) => {}
                (Some(_), _) => bail!("No tls-key set"),
                (_, Some(_)) => bail!("No tls-cert set"),
                (None, None) => {}
            }
        }
        #[cfg(not(feature = "tls"))]
        {
            args.tls_cert = None;
            args.tls_key = None;
        }

        if let Some(settings) = matches.get_many::<String>("set") {
            for setting in settings {
                apply_setting(&mut args, setting)?;
            }
        }

        Ok(args)
    }

    /// Load configuration from a TOML or YAML file.
    ///
    /// Relative paths in the file are resolved against the directory containing
    /// the configuration file, so the server can be launched from any working
    /// directory (service, shortcut, scheduled task, ...).
    fn load_config(config_path: &Path) -> Result<Args> {
        let contents = std::fs::read_to_string(config_path)
            .with_context(|| format!("Failed to read config at {}", config_path.display()))?;
        let is_toml = config_path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("toml"))
            .unwrap_or(false);
        let mut args: Args = if is_toml {
            check_toml_config(&contents)
                .with_context(|| format!("Failed to load config at {}", config_path.display()))?;
            toml::from_str(&contents)
                .with_context(|| format!("Failed to load config at {}", config_path.display()))?
        } else {
            let args: Args = serde_saphyr::from_str(&contents)
                .with_context(|| format!("Failed to load config at {}", config_path.display()))?;
            check_legacy_advanced_keys(&contents)
                .with_context(|| format!("Failed to load config at {}", config_path.display()))?;
            check_removed_keys(&contents)
                .with_context(|| format!("Failed to load config at {}", config_path.display()))?;
            args
        };

        let base_dir = match config_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let base_dir = std::fs::canonicalize(&base_dir).unwrap_or(base_dir);
        // Only rewrite `serve-path` when the file actually sets it; otherwise the
        // historical default `.` (current working directory) is kept.
        let has_serve_path = if is_toml {
            toml::from_str::<ConfigPresence>(&contents)
                .map(|p| p.serve_path.is_some())
                .unwrap_or(false)
        } else {
            serde_saphyr::from_str::<ConfigPresence>(&contents)
                .map(|p| p.serve_path.is_some())
                .unwrap_or(false)
        };
        Self::resolve_config_paths(&mut args, &base_dir, has_serve_path);
        // Keep the database next to the executable/config by default instead of
        // depending on the process working directory.
        if args.db_path.is_none() {
            args.db_path = Some(base_dir.join("cld-server.db"));
        }
        Ok(args)
    }

    fn resolve_config_paths(args: &mut Args, base_dir: &Path, has_serve_path: bool) {
        let resolve = |path: &mut PathBuf| {
            if path.is_relative() {
                *path = base_dir.join(&*path);
            }
        };
        if has_serve_path {
            resolve(&mut args.serve_path);
        }
        if let Some(path) = args.log_file.as_mut() {
            resolve(path);
        }
        if let Some(path) = args.tls_cert.as_mut() {
            resolve(path);
        }
        if let Some(path) = args.tls_key.as_mut() {
            resolve(path);
        }
        if let Some(path) = args.db_path.as_mut() {
            resolve(path);
        }
        if let Some(path) = args.data_dir.as_mut() {
            resolve(path);
        }
    }

    pub(super) fn sanitize_path<P: AsRef<Path>>(path: P) -> Result<PathBuf> {
        let path = path.as_ref();
        if !path.exists() {
            bail!("Path `{}` doesn't exist", path.display());
        }

        env::current_dir()
            .and_then(|mut p| {
                p.push(path); // If path is absolute, it replaces the current path.
                std::fs::canonicalize(p)
            })
            .with_context(|| format!("Failed to access path `{}`", path.display()))
    }
}
