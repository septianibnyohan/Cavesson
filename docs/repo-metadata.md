# Repository metadata (GitHub About panel + Topics)

The About panel (description, website, topics) and the social preview image are
repository settings, not files in the tree. [`../.github/repo-metadata.yml`](../.github/repo-metadata.yml)
is the source of truth: the script below reads it and pushes the values to the API, and
the same values are listed here for the web UI.

## Values

| Field | Value | Set in |
| --- | --- | --- |
| **Description** | Cavesson — deterministic, secure, crash-recoverable AI coding agent harness (CLI) in Rust. Built-in tools + MCP, offline replay, approval modes. | About → gear → Description |
| **Website** | <https://github.com/septianibnyohan/Cavesson/releases/latest> | About → gear → Website |
| **Topics** | `rust` `ai` `ai-agent` `ai-coding-agent` `coding-agent` `agent` `cli` `tui` `llm` `mcp` `model-context-protocol` `openai` `anthropic` `developer-tools` `terminal` `rust-cli` `sqlite` | About → gear → Topics |
| **Social preview** | [`assets/preview.png`](../assets/preview.png) — 1280×640 PNG, 77 KB | Settings → Social preview → Edit |

## Apply with the script

```bash
scripts/set-repo-metadata.sh            # dry run: wanted vs current, writes nothing
GITHUB_TOKEN=... scripts/set-repo-metadata.sh --apply
```

The token needs the classic `repo` scope, or the fine-grained **Administration: write**
permission on this repository. The script issues `PATCH /repos/{repo}` (description +
homepage) and `PUT /repos/{repo}/topics`, then prints the social-preview reminder.

Equivalent with the GitHub CLI:

```bash
gh repo edit septianibnyohan/Cavesson \
  --description "Cavesson — deterministic, secure, crash-recoverable AI coding agent harness (CLI) in Rust. Built-in tools + MCP, offline replay, approval modes." \
  --homepage "https://github.com/septianibnyohan/Cavesson/releases/latest" \
  --add-topic rust,ai,ai-agent,ai-coding-agent,coding-agent,agent,cli,tui,llm,mcp,model-context-protocol,openai,anthropic,developer-tools,terminal,rust-cli,sqlite
```

## Apply in the web UI

1. Open <https://github.com/septianibnyohan/Cavesson> → **About** (gear icon, right column).
2. Paste the description and the website URL, then add the topics one by one (lowercase,
   hyphenated, at most 20).
3. **Save changes**.
4. **Settings → Social preview → Edit** → upload `assets/preview.png`.

## Social preview image

The GitHub REST API has no endpoint for the social preview, so the image is uploaded
through the web UI. It must be 1280×640 (1.91:1) — other ratios are cropped — and under
1 MB. `assets/preview.png` is exactly that card; the brand sheet (lockups, icon sizes,
palette) is `assets/brand-sheet.png`. Both are rendered by
`scripts/generate-brand-assets.py`.

## Verify

```bash
curl -s https://api.github.com/repos/septianibnyohan/Cavesson \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["description"]); print(d["homepage"])'
curl -s https://api.github.com/repos/septianibnyohan/Cavesson/topics
```

Re-running `scripts/set-repo-metadata.sh` also prints the current values next to the wanted
ones.