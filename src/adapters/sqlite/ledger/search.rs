use super::SqliteStore;
use crate::{Channel, HistoryHit, Result, ports::HistorySearchStore};
use rusqlite::params;

impl HistorySearchStore for SqliteStore {
    fn search_history(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        query: &str,
    ) -> Result<Vec<HistoryHit>> {
        if query.chars().nth(2).is_none() {
            return self.short_history(workspace, principal, channel, query);
        }
        // A quoted phrase treats punctuation, operators and embedded quotes as literal text.
        let phrase = format!("\"{}\"", query.replace('"', "\"\""));
        let mut stmt = self.0.prepare(
            "WITH hits AS (
                SELECT t.session, min(t.seq) AS first_seq
                FROM turn_fts JOIN turns t ON t.seq=turn_fts.rowid
                JOIN sessions s ON s.id=t.session
                WHERE turn_fts MATCH ?1 AND t.phase='done'
                  AND s.workspace=?2 AND s.principal=?3 AND s.channel=?4
                GROUP BY t.session
             )
             SELECT s.name, (SELECT count(*) FROM turns x WHERE x.session=h.session
                               AND x.phase='done' AND x.seq<=h.first_seq), t.input, t.output
             FROM hits h JOIN sessions s ON s.id=h.session JOIN turns t ON t.seq=h.first_seq
             ORDER BY h.session",
        )?;
        Ok(stmt
            .query_map(
                params![phrase, workspace, principal, channel.name()],
                |row| {
                    Ok(HistoryHit {
                        name: row.get(0)?,
                        ordinal: row.get::<_, i64>(1)? as usize,
                        input: row.get(2)?,
                        output: row.get(3)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?)
    }
}

impl SqliteStore {
    // Trigram has no tokens for one or two characters. Stream only this scope's
    // completed text, borrowing SQLite buffers until a match needs to be returned.
    fn short_history(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        query: &str,
    ) -> Result<Vec<HistoryHit>> {
        let mut stmt = self.0.prepare(
            "SELECT s.id,s.name,t.input,t.output FROM sessions s
             JOIN turns t ON t.session=s.id
             WHERE s.workspace=? AND s.principal=? AND s.channel=? AND t.phase='done'
             ORDER BY s.id,t.seq",
        )?;
        let mut rows = stmt.query([workspace, principal, channel.name()])?;
        let needle = query.to_lowercase();
        let cased = needle != query.to_uppercase();
        let matches =
            |s: &str| s.contains(&needle) || (cased && s.to_lowercase().contains(&needle));
        let mut hits = Vec::new();
        let mut session = None;
        let mut ordinal = 0;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, i64>(0)?;
            if session != Some(id) {
                session = Some(id);
                ordinal = 0;
                found = false;
            }
            if found {
                continue;
            }
            ordinal += 1;
            let input = row
                .get_ref(2)?
                .as_str()
                .map_err(|_| crate::Error::DatabaseFormat)?;
            let output = row
                .get_ref(3)?
                .as_str()
                .map_err(|_| crate::Error::DatabaseFormat)?;
            if matches(input) || matches(output) {
                hits.push(HistoryHit {
                    name: row.get(1)?,
                    ordinal,
                    input: input.into(),
                    output: output.into(),
                });
                found = true;
            }
        }
        Ok(hits)
    }
}
