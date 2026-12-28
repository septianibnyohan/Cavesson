//! Transactional multi-file `apply_patch` (PRD §6.1.4).
//!
//! Pipeline: parse unified diff → stage every target file inside
//! `.agent/staging/<tx_id>/` (validating path jail, UTF-8, binary, size,
//! newline consistency) → commit all files with a backup journal → rollback
//! every file if any commit step fails.

use crate::error::{HarnessError, Result};
use crate::security::WorkspaceJail;
use crate::util::{random_id, sha256_hex};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Diff model & parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HunkLine {
    Context(String),
    Add(String),
    Remove(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_len: u32,
    pub new_start: u32,
    pub new_len: u32,
    pub lines: Vec<HunkLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePatch {
    /// `None` when the source is `/dev/null` (file creation).
    pub old_path: Option<String>,
    /// `None` when the target is `/dev/null` (file deletion).
    pub new_path: Option<String>,
    pub hunks: Vec<Hunk>,
}

impl FilePatch {
    /// The repo-relative path this patch targets (the new path, or old path for deletions).
    pub fn target_path(&self) -> Option<&str> {
        self.new_path.as_deref().or(self.old_path.as_deref())
    }
}

fn strip_diff_prefix(p: &str) -> Option<String> {
    let p = p.trim();
    if p == "/dev/null" {
        return None;
    }
    let p = p.split('\t').next().unwrap_or(p).trim();
    // strip trailing timestamp (diff -u output)
    let p = p.split("  ").next().unwrap_or(p).trim();
    let p = p
        .strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p);
    Some(p.trim_matches('"').replace('\\', "/"))
}

/// Parse a (possibly multi-file) unified diff.
pub fn parse_unified_diff(diff: &str) -> Result<Vec<FilePatch>> {
    let mut out: Vec<FilePatch> = Vec::new();
    let lines: Vec<&str> = diff.lines().collect();
    let mut i = 0usize;
    let mut cur: Option<FilePatch> = None;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("--- ") {
            // flush previous file if any
            if let Some(f) = cur.take() {
                out.push(f);
            }
            let old = strip_diff_prefix(rest);
            let new_line = lines
                .get(i + 1)
                .ok_or_else(|| HarnessError::Tool("malformed patch: `---` without `+++`".into()))?
                .trim_end_matches('\r');
            let new_rest = new_line.strip_prefix("+++ ").ok_or_else(|| {
                HarnessError::Tool(format!(
                    "malformed patch: expected `+++` after `---`, got `{}`",
                    new_line
                ))
            })?;
            let new = strip_diff_prefix(new_rest);
            cur = Some(FilePatch {
                old_path: old,
                new_path: new,
                hunks: Vec::new(),
            });
            i += 2;
            continue;
        }
        if line.starts_with("@@") {
            let hdr = parse_hunk_header(line)
                .ok_or_else(|| HarnessError::Tool(format!("malformed hunk header: `{}`", line)))?;
            let f = cur.as_mut().ok_or_else(|| {
                HarnessError::Tool("malformed patch: hunk before file header".into())
            })?;
            let mut hunk = Hunk {
                old_start: hdr.0,
                old_len: hdr.1,
                new_start: hdr.2,
                new_len: hdr.3,
                lines: Vec::new(),
            };
            i += 1;
            let mut old_seen = 0u32;
            let mut new_seen = 0u32;
            while i < lines.len() {
                let raw = lines[i].trim_end_matches('\r');
                if raw.starts_with("@@") || raw.starts_with("--- ") || raw.starts_with("diff ") {
                    break;
                }
                if raw.starts_with('\\') {
                    // "\ No newline at end of file"
                    i += 1;
                    continue;
                }
                let (kind, text) = if let Some(t) = raw.strip_prefix(' ') {
                    (' ', t.to_string())
                } else if let Some(t) = raw.strip_prefix('+') {
                    ('+', t.to_string())
                } else if let Some(t) = raw.strip_prefix('-') {
                    ('-', t.to_string())
                } else if raw.is_empty() {
                    // Some producers emit a bare empty line for an empty context line.
                    (' ', String::new())
                } else {
                    break;
                };
                match kind {
                    ' ' => {
                        hunk.lines.push(HunkLine::Context(text));
                        old_seen += 1;
                        new_seen += 1;
                    }
                    '+' => {
                        hunk.lines.push(HunkLine::Add(text));
                        new_seen += 1;
                    }
                    '-' => {
                        hunk.lines.push(HunkLine::Remove(text));
                        old_seen += 1;
                    }
                    _ => unreachable!(),
                }
                i += 1;
                if old_seen >= hunk.old_len && new_seen >= hunk.new_len {
                    // continue consuming any trailing "\ No newline" markers
                    while i < lines.len() && lines[i].starts_with('\\') {
                        i += 1;
                    }
                    break;
                }
            }
            if old_seen != hunk.old_len || new_seen != hunk.new_len {
                return Err(HarnessError::Tool(format!(
                    "malformed patch: hunk declares -{},{} +{},{} but contained -{},+{} lines",
                    hdr.0, hdr.1, hdr.2, hdr.3, old_seen, new_seen
                )));
            }
            f.hunks.push(hunk);
            continue;
        }
        // Ignore `diff --git`, `index ...`, `new file mode`, etc.
        i += 1;
    }
    if let Some(f) = cur.take() {
        out.push(f);
    }
    if out.is_empty() {
        return Err(HarnessError::Tool(
            "patch contains no file sections (expected unified diff with `---`/`+++`/`@@`)".into(),
        ));
    }
    for f in &out {
        if f.target_path().is_none() {
            return Err(HarnessError::Tool(
                "malformed patch: file section has neither old nor new path".into(),
            ));
        }
    }
    Ok(out)
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    // @@ -old_start[,old_len] +new_start[,new_len] @@ optional context
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, rest) = rest.split_once(" +")?;
    let rest = rest.split("@@").next()?.trim();
    if rest.is_empty() {
        // " +..."
    }
    let parse_range = |s: &str| -> Option<(u32, u32)> {
        let s = s.trim();
        if let Some((a, b)) = s.split_once(',') {
            Some((a.parse().ok()?, b.parse().ok()?))
        } else {
            Some((s.parse().ok()?, 1))
        }
    };
    let (os, ol) = parse_range(old_part)?;
    let (ns, nl) = parse_range(rest)?;
    Some((os, ol, ns, nl))
}

// ---------------------------------------------------------------------------
// Applying hunks to text
// ---------------------------------------------------------------------------

/// Apply hunks strictly (no fuzz): each hunk's old lines must exist verbatim,
/// searched first at the declared offset, then anywhere in the file.
pub fn apply_hunks(original: &str, hunks: &[Hunk]) -> std::result::Result<String, String> {
    let (eol, body) = split_eol(original);
    let orig_lines: Vec<&str> = split_lines(body);
    let mut out: Vec<String> = Vec::new();
    let mut cursor: usize = 0;

    for (hi, hunk) in hunks.iter().enumerate() {
        let old_seq: Vec<&str> = hunk
            .lines
            .iter()
            .filter_map(|l| match l {
                HunkLine::Context(s) | HunkLine::Remove(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let new_seq: Vec<String> = hunk
            .lines
            .iter()
            .filter_map(|l| match l {
                HunkLine::Context(s) | HunkLine::Add(s) => Some(s.clone()),
                _ => None,
            })
            .collect();

        let expected: usize = if hunk.old_len == 0 {
            // pure insertion: old_start is the line after which to insert
            (hunk.old_start as usize).min(orig_lines.len())
        } else {
            (hunk.old_start.saturating_sub(1) as usize).min(orig_lines.len())
        };

        let pos = find_hunk_position(&orig_lines, &old_seq, expected, cursor).ok_or_else(|| {
            format!(
                "hunk #{} conflict: context at -{},{} not found in file",
                hi + 1,
                hunk.old_start,
                hunk.old_len
            )
        })?;
        if pos < cursor {
            return Err(format!(
                "hunk #{} overlaps a previous hunk (out of order)",
                hi + 1
            ));
        }
        out.extend(orig_lines[cursor..pos].iter().map(|s| s.to_string()));
        out.extend(new_seq);
        cursor = pos + old_seq.len();
    }
    out.extend(orig_lines[cursor..].iter().map(|s| s.to_string()));

    let had_trailing = original.ends_with('\n') || body.is_empty() && !original.is_empty();
    let mut result = out.join(eol);
    if had_trailing && !result.is_empty() {
        result.push_str(eol);
    }
    Ok(result)
}

fn find_hunk_position(
    lines: &[&str],
    old_seq: &[&str],
    expected: usize,
    min_pos: usize,
) -> Option<usize> {
    if old_seq.is_empty() {
        return Some(expected.min(lines.len()).max(min_pos.min(lines.len())));
    }
    if old_seq.len() > lines.len() {
        return None;
    }
    let matches_at = |p: usize| -> bool {
        p + old_seq.len() <= lines.len()
            && old_seq.iter().enumerate().all(|(k, l)| lines[p + k] == *l)
    };
    let max_pos = lines.len() - old_seq.len();
    if expected <= max_pos && expected >= min_pos && matches_at(expected) {
        return Some(expected);
    }
    // search outward from the expected position
    let mut delta = 1usize;
    while delta <= lines.len() {
        if expected >= delta {
            let p = expected - delta;
            if p >= min_pos && p <= max_pos && matches_at(p) {
                return Some(p);
            }
        }
        let p = expected + delta;
        if p <= max_pos && p >= min_pos && matches_at(p) {
            return Some(p);
        }
        delta += 1;
    }
    // fall back: forward-only search from min_pos (handles insertion offsets)
    (min_pos..=max_pos).find(|p| matches_at(*p))
}

fn split_eol(s: &str) -> (&'static str, &str) {
    if s.contains("\r\n") && !has_bare_lf(s) {
        ("\r\n", s)
    } else {
        ("\n", s)
    }
}

fn has_bare_lf(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            return true;
        }
    }
    false
}

fn split_lines(body: &str) -> Vec<&str> {
    if body.is_empty() {
        return Vec::new();
    }
    let trimmed = body.strip_suffix('\n').unwrap_or(body);
    let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
    trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// Reject files with mixed newline styles.
fn check_newline_consistency(bytes: &[u8]) -> std::result::Result<(), String> {
    let s = String::from_utf8_lossy(bytes);
    if s.contains("\r\n") && has_bare_lf(&s) {
        return Err("mixed CRLF/LF newline styles".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Transactional apply
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    Created,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub action: ChangeAction,
    pub added: usize,
    pub removed: usize,
    pub sha256_before: Option<String>,
    pub sha256_after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchOutcome {
    pub tx_id: String,
    /// SHA-256 over all staged file digests (deterministic transaction checksum).
    pub checksum: String,
    pub changes: Vec<FileChange>,
}

#[derive(Debug, Clone, Default)]
pub struct PatchOptions {
    pub max_bytes: usize,
    pub max_files: usize,
    /// Fault-injection seam for tests: fail the commit after N successful writes.
    pub fail_after_commits: Option<usize>,
}

#[derive(Debug, Clone)]
struct StagedFile {
    path: String,
    target: PathBuf,
    action: ChangeAction,
    new_content: Option<Vec<u8>>,
    backup_content: Option<Vec<u8>>,
    added: usize,
    removed: usize,
}

/// Apply a unified diff transactionally inside `jail`.
pub fn apply_patch_transaction(
    jail: &WorkspaceJail,
    staging_root: &Path,
    diff: &str,
    opts: &PatchOptions,
) -> Result<PatchOutcome> {
    let patches = parse_unified_diff(diff)?;
    if patches.len() > opts.max_files.max(1) {
        return Err(HarnessError::Tool(format!(
            "patch touches {} files, exceeding max_stage_files {}",
            patches.len(),
            opts.max_files
        )));
    }
    let tx_id = random_id("tx");
    let tx_dir = staging_root.join(&tx_id);
    let new_dir = tx_dir.join("new");
    let backup_dir = tx_dir.join("backup");
    fs::create_dir_all(&new_dir).map_err(|e| {
        HarnessError::Fatal(format!(
            "cannot create staging dir {}: {}",
            new_dir.display(),
            e
        ))
    })?;
    fs::create_dir_all(&backup_dir).ok();

    let result = stage_and_commit(jail, &tx_id, &tx_dir, &new_dir, &backup_dir, &patches, opts);
    match &result {
        Ok(_) => {
            let _ = fs::remove_dir_all(&tx_dir);
        }
        Err(_) => {
            // Nothing was committed (or everything was rolled back); drop staging.
            let _ = fs::remove_dir_all(&tx_dir);
        }
    }
    result
}

fn stage_and_commit(
    jail: &WorkspaceJail,
    tx_id: &str,
    tx_dir: &Path,
    new_dir: &Path,
    backup_dir: &Path,
    patches: &[FilePatch],
    opts: &PatchOptions,
) -> Result<PatchOutcome> {
    let mut staged: Vec<StagedFile> = Vec::new();

    // ---------------- Stage phase ----------------
    for (idx, fp) in patches.iter().enumerate() {
        let target_rel = fp.target_path().unwrap().to_string();
        let target = jail.resolve(&target_rel)?;

        let old_rel = fp.old_path.clone();
        // For renames the old path must also be inside the jail.
        if let Some(o) = &old_rel {
            jail.resolve(o)?;
        }

        let existing = if old_rel.is_some() {
            fs::read(&target).ok()
        } else {
            None
        };

        let action = if old_rel.is_none() {
            if target.exists() {
                return Err(HarnessError::Tool(format!(
                    "patch conflict: `{}` already exists but patch creates it from /dev/null",
                    target_rel
                )));
            }
            ChangeAction::Created
        } else if fp.new_path.is_none() {
            ChangeAction::Deleted
        } else {
            ChangeAction::Modified
        };

        let original_bytes = existing.unwrap_or_default();
        if original_bytes.len() > opts.max_bytes {
            return Err(HarnessError::Tool(format!(
                "file `{}` is {} bytes, exceeding max_patch_bytes {}",
                target_rel,
                original_bytes.len(),
                opts.max_bytes
            )));
        }
        if original_bytes.contains(&0u8) {
            return Err(HarnessError::Tool(format!(
                "refusing to patch binary file `{}`",
                target_rel
            )));
        }
        let original_text = String::from_utf8(original_bytes.clone())
            .map_err(|_| HarnessError::Tool(format!("file `{}` is not valid UTF-8", target_rel)))?;
        if action != ChangeAction::Created {
            check_newline_consistency(&original_bytes)
                .map_err(|e| HarnessError::Tool(format!("file `{}` has {}", target_rel, e)))?;
        }

        let (new_bytes, added, removed) = if action == ChangeAction::Deleted {
            let removed = fp
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| matches!(l, HunkLine::Remove(_)))
                .count();
            (None, 0, removed)
        } else {
            let applied = apply_hunks(&original_text, &fp.hunks).map_err(|e| {
                HarnessError::Tool(format!("patch conflict in `{}`: {}", target_rel, e))
            })?;
            let added = fp
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| matches!(l, HunkLine::Add(_)))
                .count();
            let removed = fp
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| matches!(l, HunkLine::Remove(_)))
                .count();
            let bytes = applied.into_bytes();
            if bytes.len() > opts.max_bytes {
                return Err(HarnessError::Tool(format!(
                    "patched file `{}` would be {} bytes, exceeding max_patch_bytes {}",
                    target_rel,
                    bytes.len(),
                    opts.max_bytes
                )));
            }
            if bytes.contains(&0u8) {
                return Err(HarnessError::Tool(format!(
                    "patch would introduce NUL bytes into `{}` (binary content rejected)",
                    target_rel
                )));
            }
            // Validate UTF-8 explicitly.
            String::from_utf8(bytes.clone()).map_err(|_| {
                HarnessError::Tool(format!("patched `{}` is not valid UTF-8", target_rel))
            })?;
            (Some(bytes), added, removed)
        };

        // Persist the staged artifact and backup inside the transaction directory.
        if let Some(nb) = &new_bytes {
            fs::write(new_dir.join(format!("{}.staged", idx)), nb)
                .map_err(|e| HarnessError::Fatal(format!("staging write failed: {}", e)))?;
        }
        if action != ChangeAction::Created {
            fs::write(backup_dir.join(format!("{}.bak", idx)), &original_bytes)
                .map_err(|e| HarnessError::Fatal(format!("backup write failed: {}", e)))?;
        }

        staged.push(StagedFile {
            path: target_rel,
            target,
            action,
            new_content: new_bytes,
            backup_content: if action == ChangeAction::Created {
                None
            } else {
                Some(original_bytes)
            },
            added,
            removed,
        });
    }

    // Write the transaction manifest (used for crash inspection).
    let manifest = serde_json::json!({
        "tx_id": tx_id,
        "files": staged.iter().map(|s| serde_json::json!({
            "path": s.path,
            "action": s.action,
            "sha256_before": s.backup_content.as_ref().map(|b| sha256_hex(b)),
            "sha256_after": s.new_content.as_ref().map(|b| sha256_hex(b)),
        })).collect::<Vec<_>>(),
    });
    let _ = fs::write(
        tx_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    );

    // ---------------- Commit phase (with rollback journal) ----------------
    let mut committed: Vec<usize> = Vec::new();
    let mut commit_err: Option<HarnessError> = None;
    for (i, sf) in staged.iter().enumerate() {
        if let Some(n) = opts.fail_after_commits {
            if i == n {
                commit_err = Some(HarnessError::Tool(format!(
                    "injected commit failure at file #{} ({})",
                    i + 1,
                    sf.path
                )));
                break;
            }
        }
        let r = match sf.action {
            ChangeAction::Deleted => fs::remove_file(&sf.target).map_err(HarnessError::from),
            _ => write_atomic(&sf.target, sf.new_content.as_deref().unwrap_or_default()),
        };
        if let Err(e) = r {
            commit_err = Some(HarnessError::Tool(format!(
                "commit failed for `{}`: {}",
                sf.path, e
            )));
            break;
        }
        committed.push(i);
    }

    if let Some(err) = commit_err {
        // Roll back everything already committed, in reverse order.
        for &i in committed.iter().rev() {
            let sf = &staged[i];
            match (&sf.action, &sf.backup_content) {
                (ChangeAction::Created, _) => {
                    let _ = fs::remove_file(&sf.target);
                }
                (ChangeAction::Deleted, Some(b)) | (_, Some(b)) => {
                    let _ = write_atomic(&sf.target, b);
                }
                (_, None) => {}
            }
        }
        return Err(HarnessError::Tool(format!(
            "patch transaction rolled back: {}",
            err
        )));
    }

    // ---------------- Success ----------------
    let mut checksum_input = String::new();
    let mut changes = Vec::new();
    for sf in &staged {
        let after = sf.new_content.as_ref().map(|b| sha256_hex(b));
        let before = sf.backup_content.as_ref().map(|b| sha256_hex(b));
        checksum_input.push_str(&format!(
            "{}:{}:{}\n",
            sf.path,
            after.clone().unwrap_or_else(|| "deleted".into()),
            before.clone().unwrap_or_else(|| "created".into())
        ));
        changes.push(FileChange {
            path: sf.path.clone(),
            action: sf.action,
            added: sf.added,
            removed: sf.removed,
            sha256_before: before,
            sha256_after: after,
        });
    }
    Ok(PatchOutcome {
        tx_id: tx_id.to_string(),
        checksum: sha256_hex(checksum_input.as_bytes()),
        changes,
    })
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!(
        "{}.agent-tmp-{}",
        target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("file"),
        uuid::Uuid::new_v4().simple()
    ));
    fs::write(&tmp, bytes)?;
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "\
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
 }
";

    fn setup() -> (tempfile::TempDir, WorkspaceJail) {
        let td = tempfile::tempdir().unwrap();
        fs::create_dir_all(td.path().join("src")).unwrap();
        fs::write(
            td.path().join("src/a.rs"),
            "fn main() {\n    println!(\"old\");\n}\n",
        )
        .unwrap();
        let jail = WorkspaceJail::new(td.path()).unwrap();
        (td, jail)
    }

    #[test]
    fn parses_and_applies_single_file() {
        let (td, jail) = setup();
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        let out =
            apply_patch_transaction(&jail, &td.path().join(".agent/staging"), DIFF, &opts).unwrap();
        assert_eq!(out.changes.len(), 1);
        assert_eq!(out.changes[0].action, ChangeAction::Modified);
        assert_eq!(out.changes[0].added, 1);
        assert_eq!(out.changes[0].removed, 1);
        let content = fs::read_to_string(td.path().join("src/a.rs")).unwrap();
        assert!(content.contains("println!(\"new\");"));
        // staging cleaned up
        assert!(!td.path().join(".agent/staging").join(&out.tx_id).exists());
    }

    #[test]
    fn creates_and_deletes_files() {
        let (td, jail) = setup();
        let diff = "\
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+pub fn x() {}
+pub fn y() {}
--- a/src/a.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-fn main() {
-    println!(\"old\");
-}
";
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        let out =
            apply_patch_transaction(&jail, &td.path().join(".agent/staging"), diff, &opts).unwrap();
        assert_eq!(out.changes[0].action, ChangeAction::Created);
        assert_eq!(out.changes[1].action, ChangeAction::Deleted);
        assert!(td.path().join("src/new.rs").exists());
        assert!(!td.path().join("src/a.rs").exists());
    }

    #[test]
    fn rollback_restores_all_files_on_commit_failure() {
        let (td, jail) = setup();
        fs::write(td.path().join("src/b.rs"), "let b = 1;\n").unwrap();
        let diff = "\
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
 }
--- a/src/b.rs
+++ b/src/b.rs
@@ -1,1 +1,1 @@
-let b = 1;
+let b = 2;
";
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            fail_after_commits: Some(1),
        };
        let err = apply_patch_transaction(&jail, &td.path().join(".agent/staging"), diff, &opts)
            .unwrap_err();
        assert!(err.to_string().contains("rolled back"), "{}", err);
        // first file (committed then rolled back) keeps original content
        assert!(fs::read_to_string(td.path().join("src/a.rs"))
            .unwrap()
            .contains("old"));
        assert!(fs::read_to_string(td.path().join("src/b.rs"))
            .unwrap()
            .contains("let b = 1;"));
    }

    #[test]
    fn rejects_context_conflict() {
        let (td, jail) = setup();
        let diff = "\
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn main() {
-    this line does not exist
+    whatever
 }
";
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        let err = apply_patch_transaction(&jail, &td.path().join(".agent/staging"), diff, &opts)
            .unwrap_err();
        assert!(err.to_string().contains("patch conflict"));
        // untouched
        assert!(fs::read_to_string(td.path().join("src/a.rs"))
            .unwrap()
            .contains("old"));
    }

    #[test]
    fn rejects_path_traversal_in_patch() {
        let (td, jail) = setup();
        let diff = "\
--- a/../../etc/passwd
+++ b/../../etc/passwd
@@ -1,1 +1,1 @@
-root
+evil
";
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        let err = apply_patch_transaction(&jail, &td.path().join(".agent/staging"), diff, &opts)
            .unwrap_err();
        assert_eq!(err.exit_code(), 5);
    }

    #[test]
    fn rejects_binary_and_non_utf8() {
        let (td, jail) = setup();
        fs::write(td.path().join("src/bin.dat"), [0u8, 1, 2, 3]).unwrap();
        let diff = "\
--- a/src/bin.dat
+++ b/src/bin.dat
@@ -1,1 +1,1 @@
-x
+y
";
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        let err = apply_patch_transaction(&jail, &td.path().join(".agent/staging"), diff, &opts)
            .unwrap_err();
        assert!(err.to_string().contains("binary"));
    }

    #[test]
    fn preserves_crlf_files() {
        let (td, jail) = setup();
        fs::write(
            td.path().join("src/a.rs"),
            "fn main() {\r\n    println!(\"old\");\r\n}\r\n",
        )
        .unwrap();
        let opts = PatchOptions {
            max_bytes: 1_000_000,
            max_files: 10,
            ..Default::default()
        };
        apply_patch_transaction(&jail, &td.path().join(".agent/staging"), DIFF, &opts).unwrap();
        let content = fs::read_to_string(td.path().join("src/a.rs")).unwrap();
        assert!(content.contains("\r\n"));
        assert!(content.contains("new"));
    }

    #[test]
    fn malformed_patch_is_rejected() {
        assert!(parse_unified_diff("not a diff").is_err());
        assert!(parse_unified_diff("--- a/x\n+++ b/x\n@@ bad @@\n").is_err());
    }
}
