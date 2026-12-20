//! Optional metadata attached to an existing turn. The v9 reader continues
//! to understand the parent receipt, even after an older binary reopens it.
use super::{changed, session, transaction};
use crate::{Error, Key, Result, Ticket, TurnEvidence, TurnOutcome};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn settle(
    db: &mut Connection,
    ticket: &Ticket,
    evidence: TurnEvidence,
    output: Option<&str>,
) -> Result<()> {
    evidence.validate(output)?;
    let phase = match evidence.outcome {
        TurnOutcome::Completed if output.is_some() => "done",
        TurnOutcome::Cancelled => "cancelled",
        // Closed without an answer. Retain the original request ID as a tombstone.
        TurnOutcome::NotSent | TurnOutcome::Rejected | TurnOutcome::Failed => "abandoned",
        // A terminal event without a complete reply is insufficient for replay.
        TurnOutcome::Completed | TurnOutcome::CancelUnconfirmed | TurnOutcome::Unknown => "sent",
    };
    let encoded = serde_json::to_string(&evidence).map_err(|_| Error::Invalid)?;
    let tx = transaction(db)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS turn_execution (
            turn INTEGER PRIMARY KEY REFERENCES turns(seq) ON DELETE CASCADE,
            evidence TEXT NOT NULL
        ) STRICT;",
    )?;
    changed(tx.execute(
        "INSERT INTO turn_execution(turn,evidence)
         SELECT seq,?2 FROM turns WHERE ticket=?1 AND phase='sent'
         ON CONFLICT(turn) DO NOTHING",
        params![ticket.as_str(), encoded],
    )?)?;
    changed(tx.execute(
        "UPDATE turns SET phase=?2,output=?3 WHERE ticket=?1 AND phase='sent'",
        params![ticket.as_str(), phase, output],
    )?)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn read(
    db: &Connection,
    key: &Key,
    profile: &str,
    request: &str,
) -> Result<Option<TurnEvidence>> {
    let tx = db.unchecked_transaction()?;
    let Some((id, _)) = session(&tx, key, profile)? else {
        return Ok(None);
    };
    if !tx.table_exists(None, "turn_execution")? {
        return Ok(None);
    }
    let raw: Option<String> = tx
        .query_row(
            "SELECT e.evidence FROM turns t JOIN turn_execution e ON e.turn=t.seq
         WHERE t.session=?1 AND t.request=?2",
            params![id, request],
            |row| row.get(0),
        )
        .optional()?;
    decode(raw)
}

fn decode(raw: Option<String>) -> Result<Option<TurnEvidence>> {
    raw.map(|s| serde_json::from_str(&s).map_err(|_| Error::DatabaseFormat))
        .transpose()
}

// Only created on explicit use. The existing session already holds the thread.
// A trigger also removes the link when an older v9 host resolves the receipt.
impl crate::ports::TurnCheckpointStore for super::SqliteStore {
    fn checkpoint_turn(&mut self, ticket: &Ticket, turn_id: &str) -> Result<()> {
        let tx = transaction(&mut self.0)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_native_turn (
                turn INTEGER PRIMARY KEY REFERENCES turns(seq) ON DELETE CASCADE,
                native_id TEXT NOT NULL
            ) STRICT;
            CREATE TRIGGER IF NOT EXISTS clear_native_turn AFTER UPDATE OF phase ON turns
            WHEN OLD.phase='sent' AND NEW.phase!='sent'
            BEGIN
                DELETE FROM pending_native_turn WHERE turn=OLD.seq;
            END;",
        )?;
        changed(tx.execute(
            "INSERT INTO pending_native_turn(turn,native_id)
             SELECT seq,?2 FROM turns WHERE ticket=?1 AND phase='sent'
             ON CONFLICT(turn) DO UPDATE SET native_id=excluded.native_id
             WHERE pending_native_turn.native_id=excluded.native_id",
            params![ticket.as_str(), turn_id],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    fn pending_native_turn(
        &self,
        key: &Key,
        profile: &str,
        request: &str,
    ) -> Result<Option<crate::NativeTurn>> {
        let tx = self.0.unchecked_transaction()?;
        let Some((id, Some(thread))) = session(&tx, key, profile)? else {
            return Ok(None);
        };
        if !tx.table_exists(None, "pending_native_turn")? {
            return Ok(None);
        }
        let turn: Option<String> = tx
            .query_row(
                "SELECT p.native_id FROM turns t JOIN pending_native_turn p ON p.turn=t.seq
             WHERE t.session=?1 AND t.request=?2 AND t.phase='sent'",
                params![id, request],
                |row| row.get(0),
            )
            .optional()?;
        Ok(turn.map(|turn_id| crate::NativeTurn { thread, turn_id }))
    }
}

impl crate::ports::PendingTurnStore for super::SqliteStore {
    fn pending_turns(
        &self,
        workspace: &str,
        principal: &str,
        channel: crate::Channel,
        profile: &str,
    ) -> Result<Vec<crate::PendingTurn>> {
        let tx = self.0.unchecked_transaction()?;
        // Older ledgers may have neither optional table. Never mutate on lookup.
        let evidence = if tx.table_exists(None, "turn_execution")? {
            "(SELECT evidence FROM turn_execution WHERE turn=t.seq)"
        } else {
            "NULL"
        };
        let checkpoint = if tx.table_exists(None, "pending_native_turn")? {
            "EXISTS(SELECT 1 FROM pending_native_turn WHERE turn=t.seq)"
        } else {
            "0"
        };
        let mut stmt = tx.prepare(&format!(
            "SELECT s.name,t.request,t.durable,t.phase='sent',{evidence},{checkpoint}
             FROM sessions s JOIN turns t ON t.session=s.id
             WHERE s.workspace=? AND s.principal=? AND s.channel=? AND s.runtime=?
               AND t.phase IN ('opening','sent') ORDER BY t.seq"
        ))?;
        let mut rows = stmt.query([workspace, principal, channel.name(), profile])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(crate::PendingTurn {
                name: row.get(0)?,
                request: row.get(1)?,
                durable: row.get(2)?,
                dispatched: row.get(3)?,
                evidence: decode(row.get(4)?)?,
                has_checkpoint: row.get(5)?,
            });
        }
        Ok(result)
    }
}
