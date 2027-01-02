//! `cavesson chat` command.
use std::path::PathBuf;
// `HarnessError` is only needed by the non-`interactive` fallback branch.
#[cfg(not(feature = "interactive"))]
use cavesson::error::HarnessError;

/// `cavesson chat [--session ID] [--continue]` — interactive multi-episode loop.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn cmd_chat(
    // `root` is only consumed by the `interactive` REPL.
    #[allow(unused_variables)] root: PathBuf,
    session: Option<String>,
    continue_last: bool,
    mode: Option<String>,
    max_turns: Option<u32>,
    json: bool,
    timeout: Option<u64>,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    approve_pending: bool,
) -> cavesson::error::Result<i32> {
    #[allow(unused_variables)]
    let opts = cavesson::engine::ChatOptions {
        session,
        continue_last,
        json,
        max_turns,
        approve_pending,
        mode,
        provider,
        model,
        base_url,
        timeout,
    };
    #[cfg(feature = "interactive")]
    {
        cavesson::chat::run(root, opts).await
    }
    #[cfg(not(feature = "interactive"))]
    {
        // Built with `--no-default-features`: the interactive line REPL (and
        // rustyline) is not compiled. The lib still exposes the chat engine,
        // so consumers like the TUI/GUI are unaffected; this CLI subcommand
        // simply reports how to get it back.
        Err(HarnessError::Usage(
            "this binary was built without the `interactive` feature; `cavesson chat` needs it — rebuild with `--features interactive` (the default)".into(),
        ))
    }
}
