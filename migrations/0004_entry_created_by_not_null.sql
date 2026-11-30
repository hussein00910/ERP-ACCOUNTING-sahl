-- Every journal entry records who posted it. The server always fills
-- created_by; this makes the database refuse an entry without one.
-- (journal_entries is append-only, but this changes no row.)
ALTER TABLE journal_entries ALTER COLUMN created_by SET NOT NULL;
