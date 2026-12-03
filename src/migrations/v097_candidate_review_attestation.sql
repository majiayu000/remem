-- GH-1153: record whether a single approval cites the user's captured chat
-- confirmation. NULL is unattested, the value for every existing row; the
-- migration writes no data, so no memory changes G2 classification.
-- ON DELETE SET NULL (like the other captured_events references) keeps event
-- cleanup possible; a removed citation voids the G2 proof on the next read.
ALTER TABLE memory_candidates ADD COLUMN review_attestation TEXT;
ALTER TABLE memory_candidates ADD COLUMN review_confirmation_event_id INTEGER
    REFERENCES captured_events(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_memory_candidates_confirmation_event
    ON memory_candidates(review_confirmation_event_id)
    WHERE review_confirmation_event_id IS NOT NULL;
