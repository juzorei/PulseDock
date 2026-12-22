// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! CLI integration tests driving the compiled `pulsedock` binary.

use std::fs;
use std::process::{Command, Output};

use pulsedock::db::Database;
use tempfile::tempdir;

fn base_cmd() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pulsedock"));
    // Keep tests hermetic even if the developer's shell exports these.
    command.env_remove("PULSEDOCK_CONFIG");
    command.env_remove("PULSEDOCK_DB");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn version_subcommand_and_flag() {
    let expected = format!("pulsedock {}", env!("CARGO_PKG_VERSION"));

    let output = base_cmd().arg("version").output().expect("run version");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), expected);

    let output = base_cmd().arg("--version").output().expect("run --version");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), expected);

    let output = base_cmd().arg("--help").output().expect("run --help");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let help = stdout(&output);
    for needle in ["serve", "site", "migrate", "version", "--config", "--db"] {
        assert!(help.contains(needle), "help is missing {needle:?}:\n{help}");
    }
}

#[test]
fn migrate_and_site_commands_work_with_db_flag() {
    let directory = tempdir().expect("tempdir");
    let db_path = directory
        .path()
        .join("nested")
        .join("data")
        .join("pulsedock.db");

    let output = base_cmd()
        .args(["migrate", "--db"])
        .arg(&db_path)
        .output()
        .expect("run migrate");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(db_path.exists(), "migrate must create the database file");
    assert!(
        stdout(&output).contains("migrations applied"),
        "stdout: {}",
        stdout(&output)
    );

    let output = base_cmd()
        .args(["site", "add", "--db"])
        .arg(&db_path)
        .args(["--name", "My Site", "--domain", "https://Example.com/path"])
        .output()
        .expect("run site add");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let first = stdout(&output).trim().to_string();
    assert!(first.starts_with("ps_"), "unexpected site_id: {first:?}");
    assert_eq!(first.len(), 27, "site_id must be ps_ + 24 hex chars");
    assert!(
        first[3..].chars().all(|c| c.is_ascii_hexdigit()),
        "site_id must be hex: {first}"
    );

    let output = base_cmd()
        .args(["site", "add", "--db"])
        .arg(&db_path)
        .args(["--name", "Docs", "--domain", "docs.example.com"])
        .output()
        .expect("run second site add");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let second = stdout(&output).trim().to_string();
    assert!(second.starts_with("ps_"));
    assert_ne!(first, second);

    let output = base_cmd()
        .args(["site", "list", "--db"])
        .arg(&db_path)
        .output()
        .expect("run site list");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let list = stdout(&output);
    let mut lines = list.lines();
    assert_eq!(lines.next(), Some("site_id\tname\tdomain\tcreated_at"));
    let rows: Vec<&str> = lines.collect();
    assert_eq!(rows.len(), 2, "list output: {list}");
    assert!(
        rows[0].starts_with(&format!("{first}\tMy Site\texample.com\t")),
        "row 0: {}",
        rows[0]
    );
    assert!(
        rows[1].starts_with(&format!("{second}\tDocs\tdocs.example.com\t")),
        "row 1: {}",
        rows[1]
    );

    // Validation errors produce a non-zero exit code and a readable message.
    let output = base_cmd()
        .args(["site", "add", "--db"])
        .arg(&db_path)
        .args(["--name", "   ", "--domain", "example.com"])
        .output()
        .expect("run invalid site add");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("name is required"),
        "{}",
        stderr(&output)
    );

    let output = base_cmd()
        .args(["site", "add", "--db"])
        .arg(&db_path)
        .args(["--name", "Broken", "--domain", "not a domain"])
        .output()
        .expect("run invalid domain");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("domain"), "{}", stderr(&output));

    // The sites are present in the SQLite file.
    let db = Database::open(&db_path).expect("open created database");
    let sites = db.list_sites().expect("list sites");
    assert_eq!(sites.len(), 2);
    assert_eq!(sites[0].site_id, first);
    assert_eq!(sites[0].name, "My Site");
    assert_eq!(sites[0].domain, "example.com");
    assert_eq!(sites[1].site_id, second);
    assert_eq!(sites[1].domain, "docs.example.com");
}

#[test]
fn config_file_db_override_env_and_default_discovery() {
    let directory = tempdir().expect("tempdir");
    let config_db = directory.path().join("config-data").join("pulse.db");
    let override_db = directory.path().join("override-data").join("pulse.db");
    let config_path = directory.path().join("custom.toml");

    let config_db_toml = config_db.to_string_lossy().replace('\\', "/");
    fs::write(
        &config_path,
        format!(
            "listen = \"127.0.0.1:18080\"\n\
             database = \"{config_db_toml}\"\n\
             admin_token_env = \"PULSEDOCK_ADMIN_TOKEN\"\n\
             public_url = \"https://stats.example.test\"\n\
             cors_origins = [\"https://example.com\"]\n"
        ),
    )
    .expect("write config");

    // Global --config works after the nested `site add` subcommand.
    let output = base_cmd()
        .args(["site", "add", "--config"])
        .arg(&config_path)
        .args(["--name", "From Config", "--domain", "config.example"])
        .output()
        .expect("run site add with config");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let config_site = stdout(&output).trim().to_string();
    assert!(config_site.starts_with("ps_"));
    assert!(config_db.exists(), "configured database must be created");
    assert!(!override_db.exists());

    // --db overrides the database from the config file.
    let output = base_cmd()
        .args(["migrate", "--config"])
        .arg(&config_path)
        .arg("--db")
        .arg(&override_db)
        .output()
        .expect("run migrate with --db override");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(override_db.exists());

    let config_sites = Database::open(&config_db).unwrap().list_sites().unwrap();
    assert_eq!(config_sites.len(), 1);
    assert_eq!(config_sites[0].site_id, config_site);
    assert_eq!(config_sites[0].domain, "config.example");
    assert!(Database::open(&override_db)
        .unwrap()
        .list_sites()
        .unwrap()
        .is_empty());

    // PULSEDOCK_DB environment variable overrides the config file too.
    let output = base_cmd()
        .args(["site", "add", "--config"])
        .arg(&config_path)
        .args(["--name", "Env Override", "--domain", "env.example"])
        .env("PULSEDOCK_DB", &override_db)
        .output()
        .expect("run site add with env override");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let env_site = stdout(&output).trim().to_string();
    assert!(env_site.starts_with("ps_"));
    assert_ne!(env_site, config_site);

    assert_eq!(
        Database::open(&config_db)
            .unwrap()
            .list_sites()
            .unwrap()
            .len(),
        1
    );
    let override_sites = Database::open(&override_db).unwrap().list_sites().unwrap();
    assert_eq!(override_sites.len(), 1);
    assert_eq!(override_sites[0].site_id, env_site);
    assert_eq!(override_sites[0].name, "Env Override");

    // With no --config, ./pulsedock.toml is auto-loaded from the working directory.
    let default_cwd = directory.path().join("default-cwd");
    fs::create_dir_all(&default_cwd).unwrap();
    fs::write(
        default_cwd.join("pulsedock.toml"),
        "listen = \"127.0.0.1:18081\"\ndatabase = \"data/default.db\"\n",
    )
    .unwrap();
    let output = base_cmd()
        .current_dir(&default_cwd)
        .args([
            "site",
            "add",
            "--name",
            "Default Config",
            "--domain",
            "default.example",
        ])
        .output()
        .expect("run site add with default config");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let default_site = stdout(&output).trim().to_string();
    assert!(default_site.starts_with("ps_"));

    let default_db = default_cwd.join("data").join("default.db");
    assert!(
        default_db.exists(),
        "default config path must be relative to cwd"
    );
    let default_sites = Database::open(&default_db).unwrap().list_sites().unwrap();
    assert_eq!(default_sites.len(), 1);
    assert_eq!(default_sites[0].site_id, default_site);
    assert_eq!(default_sites[0].name, "Default Config");
}

#[test]
fn invalid_or_missing_config_is_reported() {
    let directory = tempdir().expect("tempdir");

    let bad_listen = directory.path().join("bad-listen.toml");
    fs::write(
        &bad_listen,
        "listen = \"not-an-address\"\ndatabase = \"x.db\"\n",
    )
    .unwrap();
    let output = base_cmd()
        .args(["site", "list", "--config"])
        .arg(&bad_listen)
        .output()
        .expect("run with bad listen");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("invalid listen address"),
        "{}",
        stderr(&output)
    );

    let bad_cors = directory.path().join("bad-cors.toml");
    fs::write(
        &bad_cors,
        "listen = \"127.0.0.1:8080\"\ndatabase = \"x.db\"\ncors_origins = [\"https://example.com/path\"]\n",
    )
    .unwrap();
    let output = base_cmd()
        .args(["site", "list", "--config"])
        .arg(&bad_cors)
        .output()
        .expect("run with bad cors");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("cors_origins"),
        "{}",
        stderr(&output)
    );

    let bad_toml = directory.path().join("broken.toml");
    fs::write(&bad_toml, "listen = [not valid toml\n").unwrap();
    let output = base_cmd()
        .args(["migrate", "--config"])
        .arg(&bad_toml)
        .output()
        .expect("run with broken toml");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("failed to parse config file"),
        "{}",
        stderr(&output)
    );

    let missing = directory.path().join("missing.toml");
    let output = base_cmd()
        .args(["migrate", "--config"])
        .arg(&missing)
        .output()
        .expect("run with missing config");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("failed to read config file"),
        "{}",
        stderr(&output)
    );
}
