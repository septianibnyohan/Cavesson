//! `cavesson-tui` — full-screen terminal UI.
//!
//! ```text
//! cavesson-tui [PATH] [--session ID] [--continue] [--mode safe|trusted|yolo]
//!              [--provider P] [--model M] [--base-url U] [--max-turns N]
//!              [--timeout MS] [--approve-pending]
//! ```
//!
//! Also reachable as `cavesson tui ...`.

use cavesson::engine::parse_launch_args;
use std::process::ExitCode;

const HELP: &str = "cavesson-tui — full-screen terminal UI for Cavesson

USAGE:
    cavesson-tui [PATH] [OPTIONS]

OPTIONS:
    --repo PATH          repository to work in (default: current directory)
    --session ID         continue a chat session
    --continue           continue the most recent chat session
    --mode MODE          safe | trusted | yolo
    --provider NAME      LLM provider kind
    --model NAME         model name
    --base-url URL       provider base URL
    --max-turns N        turn budget per prompt
    --timeout MS         request timeout
    --approve-pending    approve every confirmation automatically
    -h, --help           show this help
    -V, --version        show the version

KEYS:
    Enter send · Ctrl+J newline · Esc cancel turn · PgUp/PgDn scroll
    Tab complete /command · Ctrl+D quit · approvals: y / a / n";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", HELP);
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("cavesson-tui {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let (root, opts) = match parse_launch_args(args, cwd) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, HELP);
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to start async runtime: {}", e);
            return ExitCode::from(1);
        }
    };
    match rt.block_on(cavesson_tui::run(root, opts)) {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("error: {}", e);
            ExitCode::from(e.exit_code() as u8)
        }
    }
}
