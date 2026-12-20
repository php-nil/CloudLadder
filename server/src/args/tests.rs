use super::config::config_in_dir;
use super::*;

use assert_fs::prelude::*;

#[test]
fn test_default() {
    let cli = build_cli();
    let matches = cli.try_get_matches_from(vec![""]).unwrap();
    let args = Args::parse(matches).unwrap();
    let cwd = Args::sanitize_path(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(args.serve_path, cwd);
    assert_eq!(args.port, default_port());
    assert_eq!(args.addrs, default_addrs());
}

#[test]
fn test_args_from_cli1() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "--hidden",
            "tmp,*.log,*.lock",
            &tmpdir.to_string_lossy(),
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.serve_path, Args::sanitize_path(&tmpdir).unwrap());
    assert_eq!(args.hidden, ["tmp", "*.log", "*.lock"]);
}

#[test]
fn test_args_from_cli2() {
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "", "--hidden", "tmp", "--hidden", "*.log", "--hidden", "*.lock",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.hidden, ["tmp", "*.log", "*.lock"]);
}

#[test]
fn test_args_from_empty_config_file() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file.write_str("").unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    let cwd = Args::sanitize_path(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(args.serve_path, cwd);
    assert_eq!(args.port, default_port());
    assert_eq!(args.addrs, default_addrs());
}

#[test]
fn test_args_from_config_file1() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    let contents = format!(
        r#"
serve-path: {}
bind: 0.0.0.0
port: 3000
allow-upload: true
hidden: tmp,*.log,*.lock
"#,
        tmpdir.display()
    );
    config_file.write_str(&contents).unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.serve_path, Args::sanitize_path(&tmpdir).unwrap());
    assert_eq!(
        args.addrs,
        vec![BindAddr::IpAddr("0.0.0.0".parse().unwrap())]
    );
    assert_eq!(args.hidden, ["tmp", "*.log", "*.lock"]);
    assert_eq!(args.port, 3000);
    // allow-upload 已是 legacy 键（解析但忽略），旧配置仍能正常加载
}

#[test]
fn test_args_from_config_file2() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    let contents = r#"
bind:
  - 127.0.0.1
  - 192.168.8.10
hidden:
  - tmp
  - '*.log'
  - '*.lock'
"#;
    config_file.write_str(contents).unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(
        args.addrs,
        vec![
            BindAddr::IpAddr("127.0.0.1".parse().unwrap()),
            BindAddr::IpAddr("192.168.8.10".parse().unwrap())
        ]
    );
    assert_eq!(args.hidden, ["tmp", "*.log", "*.lock"]);
}

#[test]
fn test_advanced_settings_from_cli() {
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "--set",
            "token-expiration=1d12h",
            "--set",
            "digest-auth-timeout=45m",
            "--set",
            "resumable-upload-min-size=1g",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.set.token_expiration, Duration::from_secs(36 * 60 * 60));
    assert_eq!(args.set.digest_auth_timeout, Duration::from_secs(45 * 60));
    assert_eq!(args.set.resumable_upload_min_size, 1024 * 1024 * 1024);
}

#[test]
fn test_advanced_settings_comma_and_last_wins() {
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "--set",
            "token-expiration=1h,digest-auth-timeout=1h",
            "--set",
            "token-expiration=2h",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.set.token_expiration, Duration::from_secs(2 * 60 * 60));
    assert_eq!(args.set.digest_auth_timeout, Duration::from_secs(60 * 60));
}

#[test]
fn test_advanced_settings_from_config_file() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file
        .write_str(
            r#"
set:
  sort: mtime
  order: desc
  token-expiration: 5m30s
  digest-auth-timeout: 30m
  upload-concurrency: 3
  edit-max-size: 2m
  resumable-upload-min-size: 1024
"#,
        )
        .unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    // 旧的原生页相关设置（sort/order/upload-concurrency/edit-max-size）仍被接受但忽略。
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.set.token_expiration, Duration::from_secs(330));
    assert_eq!(args.set.digest_auth_timeout, Duration::from_secs(30 * 60));
    assert_eq!(args.set.resumable_upload_min_size, 1024);
}

#[test]
fn test_advanced_settings_override_config_file() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file
        .write_str(
            r#"
set:
  token-expiration: 1h
  digest-auth-timeout: 30m
"#,
        )
        .unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "-c",
            &config_file.to_string_lossy(),
            "--set",
            "token-expiration=2h",
            "--set",
            "digest-auth-timeout=45m",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.set.token_expiration, Duration::from_secs(2 * 60 * 60));
    assert_eq!(args.set.digest_auth_timeout, Duration::from_secs(45 * 60));
}

#[test]
fn test_advanced_settings_legacy_top_level_keys_rejected() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file
        .write_str(
            r#"
token-expiration: 1h
resumable-upload-min-size: 1m
"#,
        )
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = Args::parse(matches).unwrap_err();
    let message = format!("{err:#}");
    assert!(message.contains("`set:`"), "{message}");
    assert!(message.contains("token-expiration"), "{message}");
    assert!(message.contains("resumable-upload-min-size"), "{message}");
}

#[test]
fn test_advanced_settings_unknown_key_in_config_rejected() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file
        .write_str(
            r#"
set:
  unknown: 1
"#,
        )
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    assert!(Args::parse(matches).is_err());
}

#[test]
fn test_external_symlinks_option() {
    let cli = build_cli();
    let matches = cli.try_get_matches_from(vec![""]).unwrap();
    let args = Args::parse(matches).unwrap();
    assert!(!args.external_symlinks);

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "--external-symlinks"])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert!(args.external_symlinks);
}

#[test]
fn test_external_symlinks_config() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file.write_str("external-symlinks: true\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert!(args.external_symlinks);

    config_file.write_str("allow-symlink: true\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = Args::parse(matches).unwrap_err();
    let message = format!("{err:#}");
    assert!(message.contains("external-symlinks"), "{message}");
}

#[test]
fn test_tokengen_secret_from_cli_and_config() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file
        .write_str("tokengen-secret: config-secret\n")
        .unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.tokengen_secret.as_deref(), Some("config-secret"));

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "-c",
            &config_file.to_string_lossy(),
            "--tokengen-secret",
            "cli-secret",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.tokengen_secret.as_deref(), Some("cli-secret"));

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "--tokengen-secret", "cli-secret"])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.tokengen_secret.as_deref(), Some("cli-secret"));

    let cli = build_cli();
    let matches = cli.try_get_matches_from(vec![""]).unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.tokengen_secret, None);
}

#[test]
fn test_tokengen_secret_empty_rejected() {
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "--tokengen-secret", ""])
        .unwrap();
    assert!(Args::parse(matches).is_err());

    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.yaml");
    config_file.write_str("tokengen-secret: \"\"\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    assert!(Args::parse(matches).is_err());
}

#[test]
fn test_advanced_settings_invalid() {
    for setting in [
        "sort=name",
        "order=asc",
        "upload-concurrency=4",
        "edit-max-size=8m",
        "token-expiration=3",
        "token-expiration=0s",
        "token-expiration=3x",
        "digest-auth-timeout=bad",
        "resumable-upload-min-size=-1m",
        "unknown=value",
        "without-equals",
    ] {
        let cli = build_cli();
        let matches = cli
            .try_get_matches_from(vec!["", "--set", setting])
            .unwrap();
        assert!(
            Args::parse(matches).is_err(),
            "expected `{setting}` to be rejected"
        );
    }
}

#[test]
fn test_config_toml_basic() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    tmpdir.child("share").create_dir_all().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file
        .write_str(
            r#"
# 服务端部署配置
serve-path = "share"
bind = "0.0.0.0"
port = 3000
db = "data.db"
admin-password = "Secret123"
log-file = "server.log"
log-format = '$remote_addr "$request" $status'
compress = "medium"

[set]
token-expiration = "2h"
sort = "size"
order = "desc"
upload-concurrency = 4
"#,
        )
        .unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    let base = std::fs::canonicalize(tmpdir.path()).unwrap();
    assert_eq!(args.serve_path, base.join("share"));
    assert_eq!(
        args.addrs,
        vec![BindAddr::IpAddr("0.0.0.0".parse().unwrap())]
    );
    assert_eq!(args.port, 3000);
    assert_eq!(args.db_path, Some(base.join("data.db")));
    assert_eq!(args.admin_password.as_deref(), Some("Secret123"));
    assert_eq!(args.log_file, Some(base.join("server.log")));
    assert_eq!(args.compress, Compress::Medium);
    assert_eq!(args.set.token_expiration, Duration::from_secs(2 * 60 * 60));
    assert_eq!(
        args.config_path.as_deref(),
        Some(config_file.path())
    );
}

#[test]
fn test_config_toml_default_db_next_to_config() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("port = 8080\n").unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    let base = std::fs::canonicalize(tmpdir.path()).unwrap();
    assert_eq!(args.port, 8080);
    // serve-path omitted: keeps the default "." (current working directory)
    let cwd = Args::sanitize_path(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(args.serve_path, cwd);
    assert_eq!(args.db_path, Some(base.join("cld-server.db")));
    assert_eq!(args.admin_password, None);
}

#[test]
fn test_config_toml_cli_overrides() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let share = tmpdir.child("share");
    share.create_dir_all().unwrap();
    let other = tmpdir.child("other");
    other.create_dir_all().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file
        .write_str(
            r#"
serve-path = "share"
port = 3000
db = "data.db"
"#,
        )
        .unwrap();

    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "-c",
            &config_file.to_string_lossy(),
            other.path().to_str().unwrap(),
            "-p",
            "4000",
            "--db",
            "cli.db",
            "--admin-password",
            "cli-pass",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.serve_path, Args::sanitize_path(other.path()).unwrap());
    assert_eq!(args.port, 4000);
    assert_eq!(args.db_path, Some(PathBuf::from("cli.db")));
    assert_eq!(args.admin_password.as_deref(), Some("cli-pass"));
}

#[test]
fn test_config_toml_discovery_in_dir() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    assert!(config_in_dir(tmpdir.path()).is_none());
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("").unwrap();
    assert_eq!(
        config_in_dir(tmpdir.path()).as_deref(),
        Some(config_file.path())
    );
}

#[test]
fn test_config_toml_rejects_invalid_keys() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("serve_path = \"x\"\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = format!("{:#}", Args::parse(matches).unwrap_err());
    assert!(err.contains("serve_path"), "{err}");

    config_file.write_str("token-expiration = \"1h\"\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = format!("{:#}", Args::parse(matches).unwrap_err());
    assert!(err.contains("[set]"), "{err}");

    config_file
        .write_str("[set]\nnot-a-setting = 1\n")
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = format!("{:#}", Args::parse(matches).unwrap_err());
    assert!(err.contains("not-a-setting"), "{err}");
}

#[test]
fn test_data_dir_and_retention_defaults() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("port = 8080\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.data_dir, None);
    let r = &args.retention;
    assert_eq!(r.version_max_per_file, 20);
    assert_eq!(r.version_retain_days, 30);
    assert_eq!(r.trash_retain_days, 30);
    assert_eq!(r.trash_max_bytes, 5 * 1024 * 1024 * 1024);
    assert_eq!(r.log_retain_days, 90);
    assert_eq!(r.change_retain_days, 90);
}

#[test]
fn test_data_dir_and_retention_from_config_file() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    tmpdir.child("share").create_dir_all().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file
        .write_str(
            r#"
serve-path = "share"
data-dir = "state"
[retention]
version-max-per-file = 5
version-retain-days = 7
trash-retain-days = 14
trash-max-bytes = "1g"
log-retain-days = 30
change-retain-days = 60
"#,
        )
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let base = std::fs::canonicalize(tmpdir.path()).unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.data_dir, Some(base.join("state")));
    assert_eq!(args.retention.version_max_per_file, 5);
    assert_eq!(args.retention.version_retain_days, 7);
    assert_eq!(args.retention.trash_retain_days, 14);
    assert_eq!(args.retention.trash_max_bytes, 1024 * 1024 * 1024);
    assert_eq!(args.retention.log_retain_days, 30);
    assert_eq!(args.retention.change_retain_days, 60);
}

#[test]
fn test_data_dir_cli_overrides_config() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("data-dir = \"from-config\"\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec![
            "",
            "-c",
            &config_file.to_string_lossy(),
            "--data-dir",
            "from-cli",
        ])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.data_dir, Some(PathBuf::from("from-cli")));
}

#[test]
fn test_storage_settings_defaults_and_config() {
    use super::{StorageSettings, SynchronousMode, TempStoreMode};
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file.write_str("port = 8080\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.storage, StorageSettings::default());
    assert_eq!(args.storage.synchronous, SynchronousMode::Full);
    assert_eq!(args.storage.cache_size_kib, 4096);
    assert_eq!(args.storage.temp_store, TempStoreMode::Memory);
    assert!(args.storage.conn_pragmas().contains("PRAGMA synchronous = FULL;"));
    assert!(args.storage.conn_pragmas().contains("PRAGMA cache_size = -4096;"));
    assert!(args.storage.conn_pragmas().contains("PRAGMA temp_store = MEMORY;"));

    config_file
        .write_str(
            r#"
[storage]
synchronous = "normal"
cache-size-kib = 0
temp-store = "file"
"#,
        )
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let args = Args::parse(matches).unwrap();
    assert_eq!(args.storage.synchronous, SynchronousMode::Normal);
    assert_eq!(args.storage.cache_size_kib, 0);
    assert_eq!(args.storage.temp_store, TempStoreMode::File);
    let pragmas = args.storage.conn_pragmas();
    assert!(pragmas.contains("PRAGMA synchronous = NORMAL;"));
    assert!(!pragmas.contains("cache_size"), "0 表示使用 SQLite 默认页缓存");
    assert!(pragmas.contains("PRAGMA temp_store = FILE;"));

    // 非法枚举值必须显式报错，而不是悄悄退回默认
    config_file.write_str("[storage]\nsynchronous = \"off\"\n").unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    assert!(Args::parse(matches).is_err());

    // 未知键由 deny_unknown_fields 拒绝
    config_file
        .write_str("[storage]\nsynchronous = \"full\"\nbogus = 1\n")
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    assert!(Args::parse(matches).is_err());
}

#[test]
fn test_retention_unknown_key_rejected() {
    let tmpdir = assert_fs::TempDir::new().unwrap();
    let config_file = tmpdir.child("config.toml");
    config_file
        .write_str("[retention]\nversion-max-per-file = 3\nbogus = 1\n")
        .unwrap();
    let cli = build_cli();
    let matches = cli
        .try_get_matches_from(vec!["", "-c", &config_file.to_string_lossy()])
        .unwrap();
    let err = format!("{:#}", Args::parse(matches).unwrap_err());
    assert!(err.contains("bogus"), "{err}");
}
