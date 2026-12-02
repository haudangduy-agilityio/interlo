-- Caption corrections: one row per fix of the text that a speaker said, kept
-- beside the saved line. The saved line in `utterances` never changes. A row
-- with no text is a revert: it means "use the original text again". The newest
-- row of a line (the highest seq) decides which text is used.
--
-- Additive only: this file creates objects and changes no existing table, so a
-- build that holds only migration 1 still opens the file (D-125, D-193).
CREATE TABLE utterance_corrections (
    seq          INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id   TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    utterance_id TEXT NOT NULL,
    text         TEXT,
    created_ms   INTEGER NOT NULL
);
CREATE INDEX utterance_corrections_by_line ON utterance_corrections(utterance_id, seq);
CREATE INDEX utterance_corrections_by_meeting ON utterance_corrections(meeting_id);

-- A row is written once and never edited.
CREATE TRIGGER utterance_corrections_no_update
BEFORE UPDATE ON utterance_corrections
BEGIN
    SELECT RAISE(ABORT, 'correction is append-only');
END;

-- store_delete_open() is the function of migration 1: it returns 1 only inside
-- Store::delete_meeting.
CREATE TRIGGER utterance_corrections_no_delete
BEFORE DELETE ON utterance_corrections
WHEN store_delete_open() = 0
BEGIN
    SELECT RAISE(ABORT, 'correction is append-only');
END;

-- Only a final line of the same meeting takes a correction. INSERT OR REPLACE
-- deletes the old row without firing the delete trigger, so a taken seq is
-- refused as well.
CREATE TRIGGER utterance_corrections_final_target
BEFORE INSERT ON utterance_corrections
WHEN NOT EXISTS (
        SELECT 1 FROM utterances
        WHERE id = NEW.utterance_id AND meeting_id = NEW.meeting_id AND status = 'final')
BEGIN
    SELECT RAISE(ABORT, 'a correction needs a final line of the same meeting');
END;

CREATE TRIGGER utterance_corrections_no_replace
BEFORE INSERT ON utterance_corrections
WHEN EXISTS (SELECT 1 FROM utterance_corrections WHERE seq = NEW.seq)
BEGIN
    SELECT RAISE(ABORT, 'correction is append-only');
END;
