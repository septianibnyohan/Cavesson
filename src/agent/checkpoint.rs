//! Checkpoint persistence: snapshot the session state after every step.

use super::*;
use crate::util::sha256_hex;
use serde_json::json;

impl Agent {
    pub(crate) fn checkpoint(
        &self,
        sm: &mut StateMachine,
        sctx: &SessionCtx,
        state: State,
    ) -> Result<()> {
        let _ = sm;
        let state_name = state.as_str();
        let snapshot = json!({
            "state": state_name,
            "turn": sctx.turn,
            "turn_seq": sctx.turn_seq,
            "episode": sctx.episode,
            "chat": sctx.chat,
            "current_prompt": sctx.current_prompt,
            "history": sctx.messages,
            "completed_tool_calls": sctx.completed_calls.iter().cloned().collect::<Vec<_>>(),
            "validation_retries": sctx.validation_retries,
            "usage": self.router.usage(),
            "final_answer": sctx.final_answer,
        });
        let safe_snapshot = self.redactor.redact_json(&snapshot);
        let hash_src = serde_json::to_string(&json!({
            "turn": sctx.turn_seq,
            "episode": sctx.episode,
            "completed": sctx.completed_calls.len(),
            "messages": sctx.messages.len(),
        }))
        .unwrap_or_default();
        let state_hash = sha256_hex(hash_src.as_bytes());
        self.append_event(
            &sctx.session_id,
            Some(sctx.turn_seq),
            EV_CHECKPOINT_SAVED,
            None,
            Some("ok"),
            json!({"state": state_name, "turn": sctx.turn_seq, "episode": sctx.episode, "state_hash": state_hash}),
        )?;
        self.store.save_checkpoint(
            &sctx.session_id,
            Some(sctx.turn_seq),
            state_name,
            &safe_snapshot,
            &state_hash,
        )?;
        Ok(())
    }
}
