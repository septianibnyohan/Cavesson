//! `cavesson config init|validate|show` subcommands.
//!
//! The interactive provider wizard lives in [`super::wizard`].
use cavesson::config::{self, CliOverrides};
use cavesson::error::{HarnessError, EXIT_OK};
use cavesson::security::SecretRedactor;
use std::path::Path;

use super::*;

/// `cavesson config [--repo|--global] [init|validate|show]`.
pub(crate) async fn cmd_config(
    root: &Path,
    config_repo: bool,
    config_global: bool,
    command: Option<ConfigCmd>,
) -> cavesson::error::Result<i32> {
    match command {
        None => run_config_wizard(root, config_repo, config_global),
        Some(ConfigCmd::Init { force, repo }) => {
            let path = if repo {
                config::repo_config_path(root)
            } else {
                config::global_config_path()
            };
            if path.exists() && !force {
                return Err(HarnessError::Config(format!(
                    "{} already exists (use --force to overwrite)",
                    path.display()
                )));
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, config::DEFAULT_CONFIG_TEMPLATE)?;
            println!("wrote {}", path.display());
            Ok(EXIT_OK)
        }
        Some(ConfigCmd::Validate) => {
            let loaded = config::load(root, &CliOverrides::default())?;
            println!(
                "configuration OK: mode={} provider={} model={} max_turns={} db={}",
                loaded.config.mode,
                loaded.config.provider.kind_str(),
                loaded.config.provider.model,
                loaded.config.max_turns,
                loaded.config.storage.db_path
            );
            println!(
                "sources: repo={} ({}) global={} ({})",
                loaded.repo_config_path.display(),
                if loaded.repo_config_present {
                    "present"
                } else {
                    "absent"
                },
                loaded.global_config_path.display(),
                if loaded.global_config_present {
                    "present"
                } else {
                    "absent"
                },
            );
            Ok(EXIT_OK)
        }
        Some(ConfigCmd::Show { json: _ }) => {
            let loaded = config::load(root, &CliOverrides::default())?;
            let redactor = SecretRedactor::new();
            let v = serde_json::to_value(&loaded.config)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&redactor.redact_json(&v))?
            );
            Ok(EXIT_OK)
        }
    }
}
