//! Interactive `cavesson config` provider setup wizard.

use cavesson::config::{self, CliOverrides};
use cavesson::error::{HarnessError, Result, EXIT_OK};
use std::io::IsTerminal;
use std::path::Path;

pub(crate) fn prompt_config_line(prompt: &str) -> Result<String> {
    use std::io::Write;
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let n = std::io::stdin().read_line(&mut line)?;
    if n == 0 {
        return Err(HarnessError::Usage(
            "config wizard needs interactive input; use `cavesson config init|show|validate` for non-interactive use"
                .into(),
        ));
    }
    Ok(line
        .trim_end_matches(['\r', '\n'])
        .to_string())
}

/// Read a secret without echoing its characters. When stdin is a terminal the
/// input is masked (`*` per character) so typing and pasting (Ctrl+Shift+V /
/// middle-click, bracketed paste) give visible feedback; backspace edits and
/// Ctrl+C cancels. Non-TTY input (pipes/tests) is read as a normal line.
pub(crate) fn prompt_config_secret(prompt: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        return prompt_config_line(prompt);
    }
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::os::unix::io::AsRawFd;
        struct Guard {
            fd: i32,
            orig: libc::termios,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
                }
            }
        }

        let stdin = std::io::stdin();
        let fd = stdin.as_raw_fd();
        let mut term = std::mem::MaybeUninit::<libc::termios>::uninit();
        let ok = unsafe { libc::tcgetattr(fd, term.as_mut_ptr()) == 0 };
        if !ok {
            return prompt_config_line(prompt);
        }
        let orig = unsafe { term.assume_init() };
        let mut raw = orig;
        raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        let guard = Guard { fd, orig };
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &raw);
        }

        print!("{}", prompt);
        let _ = std::io::stdout().flush();
        // Ask the terminal to wrap pasted text in bracketed-paste markers so we
        // can strip the control sequences instead of treating them as input.
        print!("\x1b[?2004h");
        let _ = std::io::stdout().flush();

        let mut buf: Vec<u8> = Vec::new();
        let mut input = stdin.lock();
        let mut byte = [0u8; 1];
        let mut esc = false;
        let mut esc_seq = false;
        loop {
            match input.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    let b = byte[0];
                    if esc {
                        // Consume the rest of an escape / bracketed-paste marker.
                        if b == b'[' {
                            esc = false;
                            esc_seq = true;
                        } else {
                            esc = false;
                        }
                        continue;
                    }
                    if esc_seq {
                        if (0x40..=0x7e).contains(&b) {
                            esc_seq = false;
                        }
                        continue;
                    }
                    match b {
                        0x1b => {
                            esc = true;
                            continue;
                        }
                        0x03 => {
                            // Ctrl+C: cancel and restore terminal.
                            print!("\x1b[?2004l\r\n");
                            let _ = std::io::stdout().flush();
                            drop(guard);
                            return Err(HarnessError::Usage("config cancelled".into()));
                        }
                        b'\r' | b'\n' => break,
                        0x7f | 0x08 => {
                            if !buf.is_empty() {
                                // Remove one UTF-8 character.
                                let mut i = buf.len() - 1;
                                while i > 0 && (buf[i] & 0xc0) == 0x80 {
                                    i -= 1;
                                }
                                buf.truncate(i);
                                print!("\x08 \x08");
                                let _ = std::io::stdout().flush();
                            }
                            continue;
                        }
                        0x04 => {
                            if buf.is_empty() {
                                break;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    if b >= 0x20 || b == b'\t' {
                        buf.push(b);
                        print!("*");
                        let _ = std::io::stdout().flush();
                    }
                }
                Err(_) => break,
            }
        }
        print!("\x1b[?2004l\r\n");
        let _ = std::io::stdout().flush();
        drop(guard);
        Ok(String::from_utf8_lossy(&buf).trim().to_string())
    }
    #[cfg(not(unix))]
    prompt_config_line(prompt)
}

pub(crate) fn choose_api_key_env(
    kind: config::ProviderKind,
    preset: Option<&config::ProviderPreset>,
) -> String {
    // Align to the provider the user picked: a named preset has its own env
    // var, otherwise the transport kind decides (openai -> OPENAI_API_KEY, ...).
    match preset {
        Some(p) => p.api_key_env.to_string(),
        None => config::api_key_env_for_provider(kind).to_string(),
    }
}

pub(crate) fn write_provider_config(
    path: &Path,
    kind: config::ProviderKind,
    base_url: &str,
    model: &str,
    api_key_env: &str,
) -> Result<()> {
    let mut value: toml::Value = if path.exists() {
        let text = std::fs::read_to_string(path)?;
        toml::from_str(&text).map_err(|e| {
            HarnessError::Config(format!("invalid TOML in {}: {}", path.display(), e))
        })?
    } else {
        toml::from_str(config::DEFAULT_CONFIG_TEMPLATE)
            .map_err(|e| HarnessError::Config(format!("cannot build default config: {}", e)))?
    };
    let root_tbl = value
        .as_table_mut()
        .ok_or_else(|| HarnessError::Config("config root must be a table".into()))?;
    let provider = root_tbl
        .entry("provider".to_string())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let ptbl = provider
        .as_table_mut()
        .ok_or_else(|| HarnessError::Config("[provider] must be a table".into()))?;
    ptbl.insert(
        "kind".to_string(),
        toml::Value::String(kind.as_str().to_string()),
    );
    ptbl.insert(
        "base_url".to_string(),
        toml::Value::String(base_url.to_string()),
    );
    ptbl.insert("model".to_string(), toml::Value::String(model.to_string()));
    ptbl.insert(
        "api_key_env".to_string(),
        toml::Value::String(api_key_env.to_string()),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(&value)
        .map_err(|e| HarnessError::Config(format!("cannot serialize config: {}", e)))?;
    std::fs::write(path, text)?;
    Ok(())
}

pub(crate) fn run_config_wizard(root: &Path, want_repo: bool, want_global: bool) -> Result<i32> {
    let loaded = config::load(root, &CliOverrides::default())?;
    let current = loaded.config.provider.clone();
    let repo_path = config::repo_config_path(root);
    let global_path = config::global_config_path();
    let target = if want_repo {
        repo_path.clone()
    } else if want_global {
        global_path.clone()
    } else if repo_path.exists() {
        repo_path.clone()
    } else {
        global_path.clone()
    };

    println!(
        "cavesson config — interactive provider setup ({})",
        target.display()
    );
    if target == global_path && repo_path.exists() {
        println!(
            "note: {} exists and overrides global values in this repo (use `cavesson config --repo` to edit it)",
            repo_path.display()
        );
    }
    println!("[provider]");

    let kind_default = current.kind_str().to_string();
    let kind_in = prompt_config_line(&format!(
        "kind [{}] (openai|anthropic|deepseek|openrouter|groq|gemini|mock): ",
        kind_default
    ))?;
    let kind_was_default = kind_in.trim().is_empty();
    let kind_raw = if kind_was_default {
        kind_default
    } else {
        kind_in.trim().to_ascii_lowercase()
    };
    let preset = config::provider_preset(&kind_raw);
    let kind: config::ProviderKind = if let Some(p) = preset {
        p.kind
    } else {
        kind_raw
            .parse()
            .map_err(|e: HarnessError| HarnessError::Config(e.to_string()))?
    };
    let explicit_preset = preset.filter(|p| {
        !kind_was_default && !matches!(p.name, "openai" | "anthropic" | "mock")
    });
    let kind_changed = kind != current.kind;
    let (hint_base, hint_model) = match preset {
        Some(p) => (p.base_url, p.model),
        None => {
            let (base, model, _) = config::provider_hints(kind);
            (base, model)
        }
    };

    let base_default = if explicit_preset.is_some() || kind_changed {
        hint_base.to_string()
    } else {
        current.base_url.clone()
    };
    let base_in = prompt_config_line(&format!("base_url [{}]: ", base_default))?;
    let base_url = if base_in.trim().is_empty() {
        base_default
    } else {
        base_in.trim().to_string()
    };

    let model_default = if explicit_preset.is_some() || kind_changed {
        hint_model.to_string()
    } else {
        current.model.clone()
    };
    let model_in = prompt_config_line(&format!("model [{}]: ", model_default))?;
    let model = if model_in.trim().is_empty() {
        model_default
    } else {
        model_in.trim().to_string()
    };

    let api_key_env = choose_api_key_env(kind, preset);
    let has_key = !std::env::var(&api_key_env)
        .unwrap_or_default()
        .trim()
        .is_empty()
        || config::env_file_var(&api_key_env).is_some();
    let key_prompt = if has_key {
        format!(
            "api_key [${} already set; leave blank to keep]: ",
            api_key_env
        )
    } else {
        format!(
            "api_key [saved as ${} in {}; mask input, paste ok; blank to skip]: ",
            api_key_env,
            config::env_file_path().display()
        )
    };
    let key_in = prompt_config_secret(&key_prompt)?;
    let key_trim = key_in.trim().to_string();
    if !key_trim.is_empty() {
        let env_path = config::write_env_file_var(&api_key_env, &key_trim)?;
        println!(
            "saved ${} to {} (mode 0600; loaded automatically on startup)",
            api_key_env,
            env_path.display()
        );
    }

    write_provider_config(&target, kind, &base_url, &model, &api_key_env)?;
    println!("wrote {}", target.display());
    println!(
        "[provider] kind={} base_url={} model={} api_key_env={}",
        kind.as_str(),
        base_url,
        model,
        api_key_env
    );
    if key_trim.is_empty() && !has_key && kind != config::ProviderKind::Mock {
        println!(
            "note: no API key set; export {} or re-run `cavesson config`",
            api_key_env
        );
    }

    let check = config::load(root, &CliOverrides::default());
    match check {
        Ok(l) => println!(
            "configuration OK: provider={} model={}",
            l.config.provider.kind_str(),
            l.config.provider.model
        ),
        Err(e) => eprintln!("warning: config written but validation failed: {}", e),
    }
    Ok(EXIT_OK)
}
