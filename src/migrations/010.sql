-- Index only completed receipts. Rebuilding from the view must never include drafts.
CREATE VIEW completed_text AS SELECT seq,input,output FROM turns WHERE phase='done';
CREATE INDEX completed_by_session ON turns(session,seq) WHERE phase='done';
CREATE VIRTUAL TABLE turn_fts USING fts5(
    input,output,content='completed_text',content_rowid='seq',tokenize='trigram'
);
INSERT INTO turn_fts(turn_fts) VALUES ('rebuild');

CREATE TRIGGER turn_index_insert AFTER INSERT ON turns WHEN new.phase='done' BEGIN
    INSERT INTO turn_fts(rowid,input,output) VALUES (new.seq,new.input,new.output);
END;
CREATE TRIGGER turn_index_delete AFTER DELETE ON turns WHEN old.phase='done' BEGIN
    INSERT INTO turn_fts(turn_fts,rowid,input,output) VALUES ('delete',old.seq,old.input,old.output);
END;
CREATE TRIGGER turn_index_update AFTER UPDATE OF phase,input,output,seq ON turns
WHEN old.phase='done' OR new.phase='done' BEGIN
    INSERT INTO turn_fts(turn_fts,rowid,input,output)
        SELECT 'delete',old.seq,old.input,old.output WHERE old.phase='done';
    INSERT INTO turn_fts(rowid,input,output)
        SELECT new.seq,new.input,new.output WHERE new.phase='done';
END;
PRAGMA user_version = 10;
