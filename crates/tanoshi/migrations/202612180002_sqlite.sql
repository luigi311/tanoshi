-- Retain displaced IDs across bursts of switches. The browser allows a
-- request 30 seconds. Keep five minutes of history, pruning on the next switch.
DROP TRIGGER remember_previous_reader;
ALTER TABLE previous_reader ADD COLUMN retired_at INTEGER NOT NULL DEFAULT 0;
UPDATE previous_reader SET retired_at = unixepoch();
CREATE TRIGGER remember_previous_reader AFTER UPDATE OF reader_id ON user_history
WHEN OLD.reader_id IS NOT NEW.reader_id
BEGIN
    DELETE FROM previous_reader
    WHERE user_id = NEW.user_id AND chapter_id = NEW.chapter_id
        AND (reader_id = NEW.reader_id OR retired_at < unixepoch() - 300);
    INSERT INTO previous_reader(user_id, chapter_id, reader_id, save_sequence, retired_at)
    SELECT OLD.user_id, OLD.chapter_id, OLD.reader_id, OLD.save_sequence, unixepoch()
    WHERE OLD.reader_id IS NOT NULL;
END;

-- A validation failure parks all pages of a chapter until it is requeued.
ALTER TABLE download_queue ADD COLUMN validation_failures INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_download_queue_failures ON download_queue(chapter_id, validation_failures)
WHERE validation_failures > 0;
