//! SQLite WAL persistence: append-only event log (source of truth),
//! checkpoints, tool-call journal, LLM traces and episodic memory (PRD §7.2, §8, §9).

use crate::error::{HarnessError, Result};
use crate::util::{now_iso, now_millis};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;

pub const SCHEMA_VERSION: i64 = 1;

// Event type constants ------------------------------------------------------
pub const EV_SESSION_STARTED: &str = "session.started";
pub const EV_SESSION_RESUMED: &str = "session.resumed";
pub const EV_SESSION_COMPLETED: &str = "session.completed";
pub const EV_SESSION_FAILED: &str = "session.failed";
pub const EV_SESSION_CANCELLED: &str = "session.cancelled";
pub const EV_TURN_STARTED: &str = "turn.started";
pub const EV_TURN_COMPLETED: &str = "turn.completed";
pub const EV_LLM_REQUEST: &str = "llm.request";
pub const EV_LLM_RESPONSE: &str = "llm.response";
pub const EV_TOOL_VALIDATING: &str = "tool.validating";
pub const EV_TOOL_RETRY: &str = "tool.retry";
pub const EV_TOOL_STARTED: &str = "tool.started";
pub const EV_TOOL_COMPLETED: &str = "tool.completed";
pub const EV_TOOL_FAILED: &str = "tool.failed";
pub const EV_TOOL_AMBIGUOUS: &str = "tool.ambiguous_after_crash";
pub const EV_TOOL_MUTATING_EXECUTED: &str = "tool.mutating_executed";
pub const EV_APPROVAL_REQUESTED: &str = "approval.requested";
pub const EV_APPROVAL_GRANTED: &str = "approval.granted";
pub const EV_APPROVAL_DENIED: &str = "approval.denied";
pub const EV_CHECKPOINT_SAVED: &str = "checkpoint.saved";
pub const EV_SECURITY_VIOLATION: &str = "security.violation";
pub const EV_MEMORY_WRITTEN: &str = "memory.written";
pub const EV_CHAT_PROMPT: &str = "chat.prompt";
pub const EV_EPISODE_COMPLETED: &str = "episode.completed";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: String,
    pub repo_hash: String,
    pub repo_root: String,
    pub status: String,
    pub mode: String,
    pub prompt: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub max_turns: u32,
    pub created_at: String,
    pub updated_at: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub turn: u32,
    pub final_answer: Option<String>,
    /// Session kind: `oneshot` (cavesson run/resume) or `chat` (interactive REPL).
    #[serde(default = "default_kind")]
    pub kind: String,
}

fn default_kind() -> String {
    "oneshot".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub seq_id: i64,
    pub session_id: String,
    pub turn_id: Option<u32>,
    pub event_type: String,
    pub tool_call_id: Option<String>,
    pub status: Option<String>,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub id: i64,
    pub session_id: String,
    pub turn_id: Option<u32>,
    pub last_event_seq: i64,
    pub state_name: String,
    pub schema_version: i64,
    pub snapshot: Value,
    pub state_hash: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub tool_call_id: String,
    pub session_id: String,
    pub turn_id: Option<u32>,
    pub tool_name: String,
    pub arguments: Value,
    pub status: String,
    pub result: Option<Value>,
    pub output_hash: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmTraceRecord {
    pub id: i64,
    pub session_id: String,
    pub turn_id: u32,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub request: Value,
    pub response: Option<Value>,
    pub ttft_provider_ms: Option<i64>,
    pub ttft_local_overhead_ms: Option<i64>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodicEntry {
    pub id: i64,
    pub repo_hash: String,
    pub kind: String,
    pub summary: String,
    pub content: Value,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                HarnessError::Fatal(format!(
                    "cannot create state dir {}: {}",
                    parent.display(),
                    e
                ))
            })?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(
            r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY,
    repo_hash TEXT NOT NULL,
    repo_root TEXT NOT NULL,
    status TEXT NOT NULL,
    mode TEXT NOT NULL,
    prompt TEXT NOT NULL,
    provider TEXT,
    model TEXT,
    max_turns INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0,
    turn INTEGER NOT NULL DEFAULT 0,
    final_answer TEXT,
    kind TEXT NOT NULL DEFAULT 'oneshot'
);
CREATE TABLE IF NOT EXISTS events (
    seq_id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    turn_id INTEGER,
    event_type TEXT NOT NULL,
    tool_call_id TEXT,
    status TEXT,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_session ON events(session_id, seq_id);
CREATE TABLE IF NOT EXISTS checkpoints (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    turn_id INTEGER,
    last_event_seq INTEGER NOT NULL,
    state_name TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    snapshot_json TEXT NOT NULL,
    state_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_checkpoints_session ON checkpoints(session_id, id);
CREATE TABLE IF NOT EXISTS tool_calls (
    tool_call_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id INTEGER,
    tool_name TEXT NOT NULL,
    arguments_json TEXT NOT NULL,
    status TEXT NOT NULL,
    result_json TEXT,
    output_hash TEXT,
    started_at TEXT,
    completed_at TEXT,
    PRIMARY KEY (session_id, tool_call_id)
);
CREATE TABLE IF NOT EXISTS llm_traces (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    turn_id INTEGER NOT NULL,
    provider TEXT,
    model TEXT,
    request_json TEXT NOT NULL,
    response_json TEXT,
    ttft_provider_ms INTEGER,
    ttft_local_overhead_ms INTEGER,
    input_tokens INTEGER,
    output_tokens INTEGER,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_traces_session ON llm_traces(session_id, id);
CREATE TABLE IF NOT EXISTS episodic_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_hash TEXT NOT NULL,
    kind TEXT NOT NULL,
    summary TEXT NOT NULL,
    content_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_repo ON episodic_memory(repo_hash, expires_at_ms);
CREATE TABLE IF NOT EXISTS semantic_chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id TEXT NOT NULL,
    path TEXT NOT NULL,
    chunk_hash TEXT NOT NULL,
    content TEXT NOT NULL,
    embedding BLOB,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
);
"#,
        )?;
        conn.execute(
            "INSERT INTO schema_meta(key, value) VALUES('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_VERSION.to_string()],
        )?;
        // Idempotent migration: databases created before `chat` support lack
        // the `sessions.kind` column.
        let has_kind: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut found = false;
            for c in cols {
                if c? == "kind" {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_kind {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'oneshot'",
                [],
            )?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------------ sessions

    #[allow(clippy::too_many_arguments)]
    pub fn create_session(
        &self,
        session_id: &str,
        repo_hash: &str,
        repo_root: &str,
        mode: &str,
        prompt: &str,
        provider: Option<&str>,
        model: Option<&str>,
        max_turns: u32,
    ) -> Result<()> {
        let now = now_iso();
        self.lock().execute(
            "INSERT INTO sessions(session_id, repo_hash, repo_root, status, mode, prompt, provider, model, max_turns, created_at, updated_at, kind)
             VALUES(?1,?2,?3,'running',?4,?5,?6,?7,?8,?9,?9,'oneshot')",
            params![session_id, repo_hash, repo_root, mode, prompt, provider, model, max_turns, now],
        )?;
        Ok(())
    }

    /// Create a chat (interactive REPL) session. It starts in `awaiting_input`
    /// with an empty prompt; the first episode fills it in.
    #[allow(clippy::too_many_arguments)]
    pub fn create_chat_session(
        &self,
        session_id: &str,
        repo_hash: &str,
        repo_root: &str,
        mode: &str,
        provider: Option<&str>,
        model: Option<&str>,
        max_turns: u32,
    ) -> Result<()> {
        let now = now_iso();
        self.lock().execute(
            "INSERT INTO sessions(session_id, repo_hash, repo_root, status, mode, prompt, provider, model, max_turns, created_at, updated_at, kind)
             VALUES(?1,?2,?3,'awaiting_input',?4,'',?5,?6,?7,?8,?8,'chat')",
            params![session_id, repo_hash, repo_root, mode, provider, model, max_turns, now],
        )?;
        Ok(())
    }

    pub fn update_session_prompt(&self, session_id: &str, prompt: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE sessions SET prompt = ?2, updated_at = ?3 WHERE session_id = ?1",
            params![session_id, prompt, now_iso()],
        )?;
        Ok(())
    }

    /// Most recently updated chat session for a repository (`cavesson chat --continue`).
    pub fn latest_chat_session(&self, repo_hash: &str) -> Result<Option<SessionRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT session_id, repo_hash, repo_root, status, mode, prompt, provider, model, max_turns,
                        created_at, updated_at, input_tokens, output_tokens, cost_usd, turn, final_answer, kind
                 FROM sessions WHERE repo_hash = ?1 AND kind = 'chat'
                 ORDER BY updated_at DESC, created_at DESC LIMIT 1",
                params![repo_hash],
                row_to_session,
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT session_id, repo_hash, repo_root, status, mode, prompt, provider, model, max_turns,
                        created_at, updated_at, input_tokens, output_tokens, cost_usd, turn, final_answer, kind
                 FROM sessions WHERE session_id = ?1",
                params![session_id],
                row_to_session,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT session_id, repo_hash, repo_root, status, mode, prompt, provider, model, max_turns,
                    created_at, updated_at, input_tokens, output_tokens, cost_usd, turn, final_answer, kind
             FROM sessions ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], row_to_session)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_session_status(&self, session_id: &str, status: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE sessions SET status = ?2, updated_at = ?3 WHERE session_id = ?1",
            params![session_id, status, now_iso()],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_session_usage(
        &self,
        session_id: &str,
        turn: u32,
        input_tokens: u64,
        output_tokens: u64,
        cost_usd: f64,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE sessions SET turn = ?2, input_tokens = ?3, output_tokens = ?4, cost_usd = ?5,
                provider = COALESCE(?6, provider), model = COALESCE(?7, model), updated_at = ?8
             WHERE session_id = ?1",
            params![
                session_id,
                turn,
                input_tokens as i64,
                output_tokens as i64,
                cost_usd,
                provider,
                model,
                now_iso()
            ],
        )?;
        Ok(())
    }

    pub fn finalize_session(
        &self,
        session_id: &str,
        status: &str,
        final_answer: Option<&str>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE sessions SET status = ?2, final_answer = COALESCE(?3, final_answer), updated_at = ?4 WHERE session_id = ?1",
            params![session_id, status, final_answer, now_iso()],
        )?;
        Ok(())
    }

    /// Delete sessions whose `updated_at` is older than `cutoff` (RFC3339).
    pub fn prune_sessions(&self, cutoff_iso: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT session_id FROM sessions WHERE updated_at < ?1")?;
        let ids: Vec<String> = stmt
            .query_map(params![cutoff_iso], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        for id in &ids {
            conn.execute("DELETE FROM events WHERE session_id = ?1", params![id])?;
            conn.execute("DELETE FROM checkpoints WHERE session_id = ?1", params![id])?;
            conn.execute("DELETE FROM tool_calls WHERE session_id = ?1", params![id])?;
            conn.execute("DELETE FROM llm_traces WHERE session_id = ?1", params![id])?;
            conn.execute("DELETE FROM sessions WHERE session_id = ?1", params![id])?;
        }
        Ok(ids)
    }

    // ------------------------------------------------------------------ events

    pub fn append_event(
        &self,
        session_id: &str,
        turn_id: Option<u32>,
        event_type: &str,
        tool_call_id: Option<&str>,
        status: Option<&str>,
        payload: &Value,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO events(session_id, turn_id, event_type, tool_call_id, status, payload_json, created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                session_id,
                turn_id,
                event_type,
                tool_call_id,
                status,
                serde_json::to_string(payload)?,
                now_iso()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_events(&self, session_id: &str) -> Result<Vec<EventRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT seq_id, session_id, turn_id, event_type, tool_call_id, status, payload_json, created_at
             FROM events WHERE session_id = ?1 ORDER BY seq_id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let payload: String = r.get(6)?;
            Ok(EventRecord {
                seq_id: r.get(0)?,
                session_id: r.get(1)?,
                turn_id: r.get(2)?,
                event_type: r.get(3)?,
                tool_call_id: r.get(4)?,
                status: r.get(5)?,
                payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                created_at: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn last_event_seq(&self, session_id: &str) -> Result<i64> {
        let conn = self.lock();
        let v: Option<i64> = conn
            .query_row(
                "SELECT MAX(seq_id) FROM events WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(v.unwrap_or(0))
    }

    // ------------------------------------------------------------------ checkpoints

    pub fn save_checkpoint(
        &self,
        session_id: &str,
        turn_id: Option<u32>,
        state_name: &str,
        snapshot: &Value,
        state_hash: &str,
    ) -> Result<i64> {
        let conn = self.lock();
        let seq = conn
            .query_row(
                "SELECT COALESCE(MAX(seq_id), 0) FROM events WHERE session_id = ?1",
                params![session_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0);
        conn.execute(
            "INSERT INTO checkpoints(session_id, turn_id, last_event_seq, state_name, schema_version, snapshot_json, state_hash, created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                session_id,
                turn_id,
                seq,
                state_name,
                SCHEMA_VERSION,
                serde_json::to_string(snapshot)?,
                state_hash,
                now_iso()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn latest_checkpoint(&self, session_id: &str) -> Result<Option<CheckpointRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, session_id, turn_id, last_event_seq, state_name, schema_version, snapshot_json, state_hash, created_at
                 FROM checkpoints WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |r| {
                    let snap: String = r.get(6)?;
                    Ok(CheckpointRecord {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        turn_id: r.get(2)?,
                        last_event_seq: r.get(3)?,
                        state_name: r.get(4)?,
                        schema_version: r.get(5)?,
                        snapshot: serde_json::from_str(&snap).unwrap_or(Value::Null),
                        state_hash: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, turn_id, last_event_seq, state_name, schema_version, snapshot_json, state_hash, created_at
             FROM checkpoints WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let snap: String = r.get(6)?;
            Ok(CheckpointRecord {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn_id: r.get(2)?,
                last_event_seq: r.get(3)?,
                state_name: r.get(4)?,
                schema_version: r.get(5)?,
                snapshot: serde_json::from_str(&snap).unwrap_or(Value::Null),
                state_hash: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ tool calls

    #[allow(clippy::too_many_arguments)]
    pub fn tool_call_started(
        &self,
        tool_call_id: &str,
        session_id: &str,
        turn_id: u32,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO tool_calls(tool_call_id, session_id, turn_id, tool_name, arguments_json, status, started_at)
             VALUES(?1,?2,?3,?4,?5,'started',?6)
             ON CONFLICT(session_id, tool_call_id) DO UPDATE SET status = 'started', started_at = excluded.started_at, result_json = NULL, output_hash = NULL, completed_at = NULL",
            params![
                tool_call_id,
                session_id,
                turn_id,
                tool_name,
                serde_json::to_string(arguments)?,
                now_iso()
            ],
        )?;
        Ok(())
    }

    pub fn tool_call_completed(
        &self,
        session_id: &str,
        tool_call_id: &str,
        result: &Value,
        output_hash: &str,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE tool_calls SET status = 'completed', result_json = ?3, output_hash = ?4, completed_at = ?5
             WHERE session_id = ?1 AND tool_call_id = ?2",
            params![session_id, tool_call_id, serde_json::to_string(result)?, output_hash, now_iso()],
        )?;
        Ok(())
    }

    pub fn tool_call_failed(
        &self,
        session_id: &str,
        tool_call_id: &str,
        error: &Value,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE tool_calls SET status = 'failed', result_json = ?3, completed_at = ?4 WHERE session_id = ?1 AND tool_call_id = ?2",
            params![session_id, tool_call_id, serde_json::to_string(error)?, now_iso()],
        )?;
        Ok(())
    }

    pub fn tool_call_set_status(
        &self,
        session_id: &str,
        tool_call_id: &str,
        status: &str,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE tool_calls SET status = ?3 WHERE session_id = ?1 AND tool_call_id = ?2",
            params![session_id, tool_call_id, status],
        )?;
        Ok(())
    }

    pub fn get_tool_call(
        &self,
        session_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<ToolCallRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT tool_call_id, session_id, turn_id, tool_name, arguments_json, status, result_json, output_hash, started_at, completed_at
                 FROM tool_calls WHERE session_id = ?1 AND tool_call_id = ?2",
                params![session_id, tool_call_id],
                row_to_tool_call,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_tool_calls(&self, session_id: &str) -> Result<Vec<ToolCallRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT tool_call_id, session_id, turn_id, tool_name, arguments_json, status, result_json, output_hash, started_at, completed_at
             FROM tool_calls WHERE session_id = ?1 ORDER BY started_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], row_to_tool_call)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ LLM traces

    #[allow(clippy::too_many_arguments)]
    pub fn insert_llm_trace(
        &self,
        session_id: &str,
        turn_id: u32,
        provider: Option<&str>,
        model: Option<&str>,
        request: &Value,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO llm_traces(session_id, turn_id, provider, model, request_json, created_at)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                session_id,
                turn_id,
                provider,
                model,
                serde_json::to_string(request)?,
                now_iso()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_llm_trace(
        &self,
        trace_id: i64,
        response: &Value,
        ttft_provider_ms: Option<i64>,
        ttft_local_overhead_ms: Option<i64>,
        input_tokens: Option<i64>,
        output_tokens: Option<i64>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE llm_traces SET response_json = ?2, ttft_provider_ms = ?3, ttft_local_overhead_ms = ?4,
                input_tokens = ?5, output_tokens = ?6 WHERE id = ?1",
            params![
                trace_id,
                serde_json::to_string(response)?,
                ttft_provider_ms,
                ttft_local_overhead_ms,
                input_tokens,
                output_tokens
            ],
        )?;
        Ok(())
    }

    pub fn list_llm_traces(&self, session_id: &str) -> Result<Vec<LlmTraceRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, turn_id, provider, model, request_json, response_json, ttft_provider_ms,
                    ttft_local_overhead_ms, input_tokens, output_tokens, created_at
             FROM llm_traces WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let req: String = r.get(5)?;
            let resp: Option<String> = r.get(6)?;
            Ok(LlmTraceRecord {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn_id: r.get(2)?,
                provider: r.get(3)?,
                model: r.get(4)?,
                request: serde_json::from_str(&req).unwrap_or(Value::Null),
                response: resp.and_then(|s| serde_json::from_str(&s).ok()),
                ttft_provider_ms: r.get(7)?,
                ttft_local_overhead_ms: r.get(8)?,
                input_tokens: r.get(9)?,
                output_tokens: r.get(10)?,
                created_at: r.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ episodic memory

    pub fn add_episodic(
        &self,
        repo_hash: &str,
        kind: &str,
        summary: &str,
        content: &Value,
        ttl_days: u64,
    ) -> Result<i64> {
        let now = now_millis();
        let expires = now + (ttl_days as i64) * 24 * 3600 * 1000;
        let conn = self.lock();
        conn.execute(
            "INSERT INTO episodic_memory(repo_hash, kind, summary, content_json, created_at_ms, expires_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![repo_hash, kind, summary, serde_json::to_string(content)?, now, expires],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Search non-expired episodic entries scoped to `repo_hash` only.
    pub fn search_episodic(
        &self,
        repo_hash: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<EpisodicEntry>> {
        let now = now_millis();
        let conn = self.lock();
        let like = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = conn.prepare(
            "SELECT id, repo_hash, kind, summary, content_json, created_at_ms, expires_at_ms
             FROM episodic_memory
             WHERE repo_hash = ?1 AND expires_at_ms > ?2 AND (summary LIKE ?3 ESCAPE '\\' OR content_json LIKE ?3 ESCAPE '\\')
             ORDER BY created_at_ms DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![repo_hash, now, like, limit as i64], |r| {
            let content: String = r.get(4)?;
            Ok(EpisodicEntry {
                id: r.get(0)?,
                repo_hash: r.get(1)?,
                kind: r.get(2)?,
                summary: r.get(3)?,
                content: serde_json::from_str(&content).unwrap_or(Value::Null),
                created_at_ms: r.get(5)?,
                expires_at_ms: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// All non-expired entries for a repo (newest first).
    pub fn list_episodic(&self, repo_hash: &str, limit: usize) -> Result<Vec<EpisodicEntry>> {
        let now = now_millis();
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, repo_hash, kind, summary, content_json, created_at_ms, expires_at_ms
             FROM episodic_memory WHERE repo_hash = ?1 AND expires_at_ms > ?2
             ORDER BY created_at_ms DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![repo_hash, now, limit as i64], |r| {
            let content: String = r.get(4)?;
            Ok(EpisodicEntry {
                id: r.get(0)?,
                repo_hash: r.get(1)?,
                kind: r.get(2)?,
                summary: r.get(3)?,
                content: serde_json::from_str(&content).unwrap_or(Value::Null),
                created_at_ms: r.get(5)?,
                expires_at_ms: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Remove expired entries; returns how many were deleted.
    pub fn prune_expired_memory(&self) -> Result<usize> {
        let now = now_millis();
        let n = self.lock().execute(
            "DELETE FROM episodic_memory WHERE expires_at_ms <= ?1",
            params![now],
        )?;
        Ok(n)
    }

    pub fn integrity_check(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("PRAGMA integrity_check")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        session_id: r.get(0)?,
        repo_hash: r.get(1)?,
        repo_root: r.get(2)?,
        status: r.get(3)?,
        mode: r.get(4)?,
        prompt: r.get(5)?,
        provider: r.get(6)?,
        model: r.get(7)?,
        max_turns: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        input_tokens: r.get::<_, i64>(11)? as u64,
        output_tokens: r.get::<_, i64>(12)? as u64,
        cost_usd: r.get(13)?,
        turn: r.get(14)?,
        final_answer: r.get(15)?,
        kind: r.get(16)?,
    })
}

fn row_to_tool_call(r: &rusqlite::Row<'_>) -> rusqlite::Result<ToolCallRecord> {
    let args: String = r.get(4)?;
    let result: Option<String> = r.get(6)?;
    Ok(ToolCallRecord {
        tool_call_id: r.get(0)?,
        session_id: r.get(1)?,
        turn_id: r.get(2)?,
        tool_name: r.get(3)?,
        arguments: serde_json::from_str(&args).unwrap_or(Value::Null),
        status: r.get(5)?,
        result: result.and_then(|s| serde_json::from_str(&s).ok()),
        output_hash: r.get(7)?,
        started_at: r.get(8)?,
        completed_at: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_are_append_only_and_ordered() {
        let s = Store::open_in_memory().unwrap();
        s.create_session("ses_1", "rh", "/repo", "safe", "fix tests", None, None, 6)
            .unwrap();
        let a = s
            .append_event(
                "ses_1",
                Some(1),
                EV_SESSION_STARTED,
                None,
                Some("running"),
                &json!({}),
            )
            .unwrap();
        let b = s
            .append_event(
                "ses_1",
                Some(1),
                EV_TURN_STARTED,
                None,
                Some("running"),
                &json!({"turn": 1}),
            )
            .unwrap();
        assert!(b > a);
        let evs = s.list_events("ses_1").unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].event_type, EV_SESSION_STARTED);
        assert_eq!(s.last_event_seq("ses_1").unwrap(), b);
    }

    #[test]
    fn checkpoint_tracks_last_event_seq() {
        let s = Store::open_in_memory().unwrap();
        s.create_session("ses_1", "rh", "/repo", "safe", "p", None, None, 6)
            .unwrap();
        s.append_event("ses_1", Some(1), EV_TURN_STARTED, None, None, &json!({}))
            .unwrap();
        s.save_checkpoint("ses_1", Some(1), "Checkpointing", &json!({"k": 1}), "abc")
            .unwrap();
        let cp = s.latest_checkpoint("ses_1").unwrap().unwrap();
        assert_eq!(cp.last_event_seq, 1);
        assert_eq!(cp.state_name, "Checkpointing");
        assert_eq!(cp.snapshot["k"], 1);
    }

    #[test]
    fn episodic_memory_is_repo_isolated_and_ttl_filtered() {
        let s = Store::open_in_memory().unwrap();
        s.add_episodic(
            "repo_a",
            "decision",
            "use caching for discounts",
            &json!({}),
            30,
        )
        .unwrap();
        s.add_episodic(
            "repo_b",
            "decision",
            "use caching for invoices",
            &json!({}),
            30,
        )
        .unwrap();
        // expired entry for repo_b
        let expired = now_millis() - 1000;
        s.lock()
            .execute(
                "INSERT INTO episodic_memory(repo_hash, kind, summary, content_json, created_at_ms, expires_at_ms)
                 VALUES('repo_b','decision','stale expired note', '{}', ?1, ?2)",
                params![expired - 10_000, expired],
            )
            .unwrap();
        let res_a = s.search_episodic("repo_b", "caching", 10).unwrap();
        assert_eq!(res_a.len(), 1);
        assert!(res_a[0].summary.contains("invoices"));
        let res_expired = s.search_episodic("repo_b", "stale", 10).unwrap();
        assert!(res_expired.is_empty());
        assert_eq!(s.prune_expired_memory().unwrap(), 1);
    }

    #[test]
    fn tool_calls_journal() {
        let s = Store::open_in_memory().unwrap();
        s.tool_call_started("tc1", "ses", 1, "read_file", &json!({"path": "a"}))
            .unwrap();
        assert_eq!(
            s.get_tool_call("ses", "tc1").unwrap().unwrap().status,
            "started"
        );
        s.tool_call_completed("ses", "tc1", &json!({"content": "x"}), "hash")
            .unwrap();
        let rec = s.get_tool_call("ses", "tc1").unwrap().unwrap();
        // same tool_call_id in another session does not collide
        s.tool_call_started("tc1", "ses2", 1, "read_file", &json!({"path": "b"}))
            .unwrap();
        assert_eq!(
            s.get_tool_call("ses2", "tc1").unwrap().unwrap().status,
            "started"
        );
        assert_eq!(
            s.get_tool_call("ses", "tc1").unwrap().unwrap().status,
            "completed"
        );
        assert_eq!(rec.status, "completed");
        assert_eq!(rec.output_hash.as_deref(), Some("hash"));
    }

    #[test]
    fn integrity_check_ok() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.integrity_check().unwrap(), vec!["ok".to_string()]);
    }
}
