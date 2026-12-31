//! `cavesson chat` command.
use std::path::PathBuf;



/// `cavesson chat [--session ID] [--continue]` — interactive multi-episode loop.
pub(crate) async fn cmd_chat(
    root: PathBuf,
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
    cavesson::chat::run(root, opts).await
}
