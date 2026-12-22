mod evidence;
mod images;
mod search;
use super::{SqliteStore, changed, transaction};
use crate::{
    Channel, Claim, Error, Key, Pending, Result, Start, State, Ticket, Turn, TurnCounts,
    Unfinished,
    ports::{ConversationStore, ExecutionStore},
};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn decode_state(phase: &str, output: Option<String>) -> Result<State> {
    match (phase, output) {
        ("queued", None) => Ok(State::Queued),
        ("opening", None) => Ok(State::Opening),
        ("sent", None) => Ok(State::Sent),
        ("done", Some(output)) => Ok(State::Done { output }),
        ("abandoned", None) => Ok(State::Abandoned),
        ("cancelled", None) => Ok(State::Cancelled),
        _ => Err(Error::DatabaseFormat),
    }
}

fn session(db: &Connection, key: &Key, runtime: &str) -> Result<Option<(i64, Option<String>)>> {
    let row: Option<(i64, String, Option<String>)> = db.query_row(
        "SELECT id,runtime,thread FROM sessions WHERE workspace=? AND principal=? AND channel=? AND name=?",
        key.parts(),
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    match row {
        Some((id, owner, resume)) if owner == runtime => Ok(Some((id, resume))),
        Some(_) => Err(Error::RuntimeMismatch),
        None => Ok(None),
    }
}

fn ensure_session(db: &Connection, key: &Key, runtime: &str) -> Result<(i64, Option<String>)> {
    if let Some(existing) = session(db, key, runtime)? {
        return Ok(existing);
    }
    let id = db.query_row(
        "INSERT INTO sessions(workspace,principal,channel,name,runtime)
         VALUES (?,?,?,?,?) RETURNING id",
        params![
            key.workspace,
            key.principal,
            key.channel.name(),
            key.name,
            runtime
        ],
        |r| r.get(0),
    )?;
    Ok((id, None))
}

fn prior(
    db: &Connection,
    id: i64,
    request: &str,
    input: &str,
    manifest: &str,
) -> Result<Option<State>> {
    let row: Option<(String, String, Option<String>, String)> = db
        .query_row(
            "SELECT input,phase,output,images FROM turns WHERE session=? AND request=?",
            params![id, request],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    match row {
        Some((original, phase, output, saved)) if original == input && saved == manifest => {
            Ok(Some(decode_state(&phase, output)?))
        }
        Some(_) => Err(Error::Conflict),
        None => Ok(None),
    }
}

impl ExecutionStore for SqliteStore {
    fn begin(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<Start> {
        let manifest = images::manifest(images)?;
        let tx = transaction(&mut self.0)?;
        let (id, resume) = ensure_session(&tx, key, runtime)?;
        if let Some(state) = prior(&tx, id, request, input, &manifest)? {
            return state.replay();
        }
        if tx
            .prepare(
                "SELECT 1 FROM turns WHERE session=? AND phase IN ('queued','opening','sent')",
            )?
            .exists([id])?
        {
            return Err(Error::Pending);
        }
        let ticket = tx.query_row(
            "INSERT INTO turns(session,request,input,images,phase) VALUES (?,?,?,?,'opening') RETURNING ticket",
            params![id, request, input, manifest],
            |r| r.get(0),
        )?;
        images::save(&tx, tx.last_insert_rowid(), images)?;
        tx.commit()?;
        Ok(Start::Ready {
            ticket: Ticket(ticket),
            resume,
        })
    }

    fn claim_next(&mut self, key: &Key, runtime: &str) -> Result<Option<Claim>> {
        self.claim_head(key, runtime, None)
    }

    fn claim_expected(&mut self, key: &Key, runtime: &str, request: &str) -> Result<Option<Claim>> {
        self.claim_head(key, runtime, Some(request))
    }

    fn bind(&mut self, ticket: &Ticket, thread: &str) -> Result<()> {
        let tx = transaction(&mut self.0)?;
        changed(tx.execute(
            "UPDATE turns SET phase='sent' WHERE ticket=? AND phase='opening'",
            [&ticket.0],
        )?)?;
        let n = tx.execute(
            "UPDATE OR IGNORE sessions SET thread=?1
             WHERE id=(SELECT session FROM turns WHERE ticket=?2)
             AND (thread IS NULL OR thread=?1)",
            params![thread, ticket.0],
        )?;
        if n != 1 {
            return Err(Error::ThreadMismatch);
        }
        tx.commit()?;
        Ok(())
    }

    fn complete(&mut self, ticket: &Ticket, output: &str) -> Result<()> {
        changed(self.0.execute(
            "UPDATE turns SET phase='done',output=? WHERE ticket=? AND phase='sent'",
            params![output, ticket.0],
        )?)
    }

    fn complete_with_parts(
        &mut self,
        ticket: &Ticket,
        output: &str,
        parts: &crate::TurnParts,
    ) -> Result<()> {
        if parts.items.is_empty() && parts.files.is_none() && !parts.truncated {
            return self.complete(ticket, output);
        }
        let body = serde_json::to_string(parts).map_err(|_| Error::Invalid)?;
        let tx = transaction(&mut self.0)?;
        let seq=tx.query_row(
            "UPDATE turns SET phase='done',output=? WHERE ticket=? AND phase='sent' RETURNING seq",
            params![output,ticket.0],|r|r.get::<_,i64>(0)
        ).optional()?.ok_or(Error::Stale)?;
        changed(tx.execute(
            "INSERT INTO turn_parts(turn,body) VALUES(?,?)",
            params![seq, body],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    fn cancel_open(&mut self, ticket: &Ticket) -> Result<()> {
        let tx = transaction(&mut self.0)?;
        if tx.execute(
            "UPDATE turns SET phase='queued' WHERE ticket=? AND phase='opening' AND durable=1",
            [&ticket.0],
        )? == 1
        {
            tx.commit()?;
            return Ok(());
        }
        let id: i64 = tx
            .query_row(
                "DELETE FROM turns WHERE ticket=? AND phase='opening' RETURNING session",
                [&ticket.0],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Stale)?;
        tx.execute(
            "DELETE FROM sessions WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM turns WHERE session=?1)",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn settle_turn(
        &mut self,
        ticket: &Ticket,
        evidence: crate::TurnEvidence,
        output: Option<&str>,
    ) -> Result<()> {
        evidence::settle(&mut self.0, ticket, evidence, output)
    }

    fn turn_evidence(
        &self,
        key: &Key,
        profile: &str,
        request: &str,
    ) -> Result<Option<crate::TurnEvidence>> {
        evidence::read(&self.0, key, profile, request)
    }

    fn confirm_cancel(&mut self, ticket: &Ticket) -> Result<()> {
        changed(self.0.execute(
            "UPDATE turns SET phase='cancelled' WHERE ticket=? AND phase IN ('opening','sent')",
            [&ticket.0],
        )?)
    }
}

impl crate::ports::SessionSummaryStore for SqliteStore {
    fn summaries(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<crate::SessionSummary>> {
        // Aggregate only keys/counters. Fetch one input per session by rowid.
        let mut stmt = self.0.prepare(
            "WITH completed AS (
                SELECT s.id, s.name, MIN(t.seq) AS first_seq, MAX(t.seq) AS last_seq, COUNT(*) AS n
                FROM sessions s JOIN turns t ON t.session=s.id
                WHERE s.workspace=? AND s.principal=? AND s.channel=? AND t.phase='done'
                GROUP BY s.id
             )
             SELECT c.name, COALESCE(NULLIF(a.title,''),t.input), c.n, c.last_seq FROM completed c
             LEFT JOIN agent_titles a ON a.session=c.id
             JOIN turns t ON t.seq=c.first_seq ORDER BY c.last_seq DESC",
        )?;
        Ok(stmt
            .query_map([workspace, principal, channel.name()], |row| {
                let input: String = row.get(1)?;
                Ok(crate::SessionSummary {
                    name: row.get(0)?,
                    title: input
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(96)
                        .collect(),
                    turn_count: row.get(2)?,
                    last_sequence: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

impl ConversationStore for SqliteStore {
    fn enqueue(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<State> {
        let manifest = images::manifest(images)?;
        let tx = transaction(&mut self.0)?;
        let (id, _) = ensure_session(&tx, key, runtime)?;
        if let Some(state) = prior(&tx, id, request, input, &manifest)? {
            return Ok(state);
        }
        tx.execute(
            "INSERT INTO turns(session,request,input,images,phase,durable) VALUES (?,?,?,?,'queued',1)",
            params![id, request, input, manifest],
        )?;
        images::save(&tx, tx.last_insert_rowid(), images)?;
        tx.commit()?;
        Ok(State::Queued)
    }

    fn pending(&self, key: &Key) -> Result<Option<Pending>> {
        Ok(self.0.query_row(
            "SELECT request,ticket,phase='sent' FROM turns t JOIN sessions s ON s.id=t.session
             WHERE workspace=? AND principal=? AND channel=? AND name=? AND phase IN ('opening','sent')",
            key.parts(), |r| Ok(Pending {
                request: r.get(0)?,
                ticket: Ticket(r.get(1)?),
                dispatched: r.get(2)?,
            })).optional()?)
    }

    fn abandon(&mut self, ticket: &Ticket) -> Result<()> {
        changed(self.0.execute(
            "UPDATE turns SET phase='abandoned' WHERE ticket=? AND phase='sent'",
            [&ticket.0],
        )?)
    }

    fn cancel_queued(&mut self, key: &Key, request: &str) -> Result<()> {
        changed(self.0.execute(
            "UPDATE turns SET phase='cancelled' WHERE session=(
              SELECT id FROM sessions WHERE workspace=? AND principal=? AND channel=? AND name=?
             ) AND request=? AND phase='queued'",
            params![
                key.workspace,
                key.principal,
                key.channel.name(),
                key.name,
                request
            ],
        )?)
    }

    fn status(&self, key: &Key, request: &str) -> Result<Option<State>> {
        let row: Option<(String, Option<String>)> = self
            .0
            .query_row(
                "SELECT phase,output FROM turns t JOIN sessions s ON s.id=t.session
             WHERE workspace=? AND principal=? AND channel=? AND name=? AND request=?",
                params![
                    key.workspace,
                    key.principal,
                    key.channel.name(),
                    key.name,
                    request
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(phase, output)| decode_state(&phase, output))
            .transpose()
    }

    fn unfinished(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<Unfinished>> {
        let mut stmt = self.0.prepare(
            "SELECT name,runtime,request,phase,durable FROM sessions s JOIN turns t ON s.id=t.session
             WHERE workspace=? AND principal=? AND channel=? AND phase IN ('queued','opening','sent') ORDER BY seq")?;
        let mut rows = stmt.query([workspace, principal, channel.name()])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(Unfinished {
                name: row.get(0)?,
                runtime: row.get(1)?,
                request: row.get(2)?,
                state: decode_state(&row.get::<_, String>(3)?, None)?,
                durable: row.get(4)?,
            });
        }
        Ok(result)
    }

    fn turn_parts(
        &self,
        key: &Key,
        requests: &[&str],
    ) -> Result<std::collections::HashMap<String, crate::TurnParts>> {
        let [workspace, principal, channel, name] = key.parts();
        let ids = serde_json::to_string(requests).map_err(|_| Error::Invalid)?;
        let mut stmt = self.0.prepare(
            "SELECT t.request,p.body FROM sessions s CROSS JOIN json_each(?5) wanted
             JOIN turns t ON t.session=s.id AND t.request=wanted.value
             JOIN turn_parts p ON p.turn=t.seq WHERE s.workspace=?1 AND s.principal=?2
             AND s.channel=?3 AND s.name=?4 AND t.phase='done'",
        )?;
        let mut rows = stmt.query(params![workspace, principal, channel, name, ids])?;
        let mut result = std::collections::HashMap::new();
        while let Some(row) = rows.next()? {
            let body: String = row.get(1)?;
            // A corrupt or future display record must never make the transcript unreadable.
            if let Ok(parts) = serde_json::from_str(&body) {
                result.insert(row.get(0)?, parts);
            }
        }
        Ok(result)
    }

    fn history(&self, key: &Key) -> Result<Vec<Turn>> {
        let mut stmt = self.0.prepare(
            "SELECT request,input,output,images FROM turns t JOIN sessions s ON s.id=t.session
             WHERE workspace=? AND principal=? AND channel=? AND name=? AND phase='done' ORDER BY seq",
        )?;
        Ok(stmt
            .query_map(key.parts(), |r| {
                let media: Vec<crate::ImageRef> = serde_json::from_str(&r.get::<_, String>(3)?)
                    .map_err(|err| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(err),
                        )
                    })?;
                let (audio, images) = media.into_iter().partition(crate::ImageRef::is_audio);
                Ok(Turn {
                    images,
                    audio,
                    request: r.get(0)?,
                    input: r.get(1)?,
                    output: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn history_page(
        &self,
        key: &Key,
        before: Option<i64>,
        limit: usize,
    ) -> Result<crate::HistoryPage> {
        let total_i64: i64 = self.0.query_row(
            "SELECT count(*) FROM turns t JOIN sessions s ON s.id=t.session
             WHERE s.workspace=? AND s.principal=? AND s.channel=? AND s.name=? AND t.phase='done'",
            key.parts(),
            |r| r.get(0),
        )?;
        let total = usize::try_from(total_i64.max(0)).unwrap_or(0);
        if limit == 0 || total == 0 {
            return Ok(crate::HistoryPage {
                turns: Vec::new(),
                total,
                next_before: None,
                has_more: false,
            });
        }
        let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let [workspace, principal, channel, name] = key.parts();
        let mut stmt = self.0.prepare(
            "SELECT t.seq,t.request,t.input,t.output,t.images
             FROM turns t JOIN sessions s ON s.id=t.session
             WHERE s.workspace=?1 AND s.principal=?2 AND s.channel=?3 AND s.name=?4
               AND t.phase='done' AND (?5 IS NULL OR t.seq < ?5)
             ORDER BY t.seq DESC LIMIT ?6",
        )?;
        let mut rows: Vec<(i64, Turn)> = stmt
            .query_map(
                params![workspace, principal, channel, name, before, fetch],
                |r| {
                    let media: Vec<crate::ImageRef> = serde_json::from_str(&r.get::<_, String>(4)?)
                        .map_err(|err| {
                            rusqlite::Error::FromSqlConversionFailure(
                                4,
                                rusqlite::types::Type::Text,
                                Box::new(err),
                            )
                        })?;
                    let (audio, images) = media.into_iter().partition(crate::ImageRef::is_audio);
                    Ok((
                        r.get(0)?,
                        Turn {
                            images,
                            audio,
                            request: r.get(1)?,
                            input: r.get(2)?,
                            output: r.get(3)?,
                        },
                    ))
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        rows.reverse();
        let next_before = if has_more {
            rows.first().map(|(seq, _)| *seq)
        } else {
            None
        };
        let turns = rows.into_iter().map(|(_, turn)| turn).collect();
        Ok(crate::HistoryPage {
            turns,
            total,
            next_before,
            has_more,
        })
    }

    fn list(&self, workspace: &str, principal: &str, channel: Channel) -> Result<Vec<String>> {
        let mut stmt = self.0.prepare("SELECT s.name FROM sessions s JOIN turns t ON s.id=t.session
            WHERE workspace=? AND principal=? AND channel=? AND t.phase='done' GROUP BY s.id ORDER BY MAX(t.seq) DESC")?;
        Ok(stmt
            .query_map([workspace, principal, channel.name()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn turn_counts(&self, key: &Key) -> Result<TurnCounts> {
        Ok(self.0.query_row(
            "SELECT count(*) FILTER (WHERE phase='queued'), count(*) FILTER (WHERE phase='opening'),
                    count(*) FILTER (WHERE phase='sent'), count(*) FILTER (WHERE phase='done'),
                    count(*) FILTER (WHERE phase='abandoned'), count(*) FILTER (WHERE phase='cancelled')
             FROM turns t JOIN sessions s ON s.id=t.session
             WHERE s.workspace=? AND s.principal=? AND s.channel=? AND s.name=?",
            key.parts(),
            |r| Ok(TurnCounts {
                queued: r.get(0)?,
                opening: r.get(1)?,
                sent: r.get(2)?,
                done: r.get(3)?,
                abandoned: r.get(4)?,
                cancelled: r.get(5)?,
            }),
        )?)
    }
}

impl SqliteStore {
    fn claim_head(
        &mut self,
        key: &Key,
        runtime: &str,
        expected: Option<&str>,
    ) -> Result<Option<Claim>> {
        let tx = transaction(&mut self.0)?;
        let Some((id, resume)) = session(&tx, key, runtime)? else {
            return Ok(None);
        };
        if tx
            .prepare("SELECT 1 FROM turns WHERE session=? AND phase IN ('opening','sent')")?
            .exists([id])?
        {
            return Err(Error::Pending);
        }
        let claim = tx.query_row(
            "UPDATE turns SET phase='opening',ticket=lower(hex(randomblob(16)))
             WHERE seq=(SELECT seq FROM turns WHERE session=?1 AND phase='queued' ORDER BY seq LIMIT 1)
             AND (?2 IS NULL OR request=?2)
             RETURNING ticket,request,input,seq,images",
            params![id,expected],
            |r| Ok((
                Ticket(r.get(0)?), r.get(1)?, r.get(2)?,
                r.get::<_, i64>(3)?, r.get::<_, String>(4)?,
            )),
        ).optional()?;
        let Some((ticket, request, input, seq, manifest)) = claim else {
            return Ok(None);
        };
        let images = images::load(&tx, seq, &manifest)?;
        let claim = Claim {
            ticket,
            request,
            input,
            resume,
            images,
        };
        tx.commit()?;
        Ok(Some(claim))
    }
}

impl SqliteStore {
    #[cfg(feature = "native")]
    pub(crate) fn idle_thread(&self, key: &Key, profile: &str) -> Result<String> {
        let Some((id, Some(thread))) = session(&self.0, key, profile)? else {
            return Err(Error::ThreadMismatch);
        };
        if self
            .0
            .prepare(
                "SELECT 1 FROM turns WHERE session=? AND phase IN ('queued','opening','sent')",
            )?
            .exists([id])?
        {
            return Err(Error::Pending);
        }
        Ok(thread)
    }

    #[cfg(feature = "native")]
    pub(crate) fn missing_title(&self, key: &Key, profile: &str) -> Result<Option<String>> {
        let Some((id, thread)) = session(&self.0, key, profile)? else {
            return Ok(None);
        };
        if self
            .0
            .prepare("SELECT 1 FROM agent_titles WHERE session=?")?
            .exists([id])?
        {
            return Ok(None);
        }
        Ok(thread)
    }

    pub(crate) fn cache_title(
        &mut self,
        key: &Key,
        profile: &str,
        thread: &str,
        title: &str,
        replace: bool,
    ) -> Result<bool> {
        let tx = transaction(&mut self.0)?;
        let Some((id, Some(bound))) = session(&tx, key, profile)? else {
            return Err(Error::ThreadMismatch);
        };
        if bound != thread {
            return Err(Error::ThreadMismatch);
        }
        let n = tx.execute(
            "INSERT INTO agent_titles(session,title) VALUES(?1,?2)
            ON CONFLICT(session) DO UPDATE SET title=excluded.title WHERE ?3",
            params![id, title, replace],
        )?;
        tx.commit()?;
        Ok(n == 1)
    }
}
