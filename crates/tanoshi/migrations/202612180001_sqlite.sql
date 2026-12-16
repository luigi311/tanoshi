-- A reload or a second tab can save while an older request is in flight.
-- Retain the last sequence for recent readers only when switching readers.
CREATE TABLE previous_reader (
    user_id INTEGER NOT NULL,
    chapter_id INTEGER NOT NULL,
    reader_id INTEGER NOT NULL,
    save_sequence INTEGER NOT NULL,
    PRIMARY KEY (user_id, chapter_id, reader_id),
    FOREIGN KEY (user_id, chapter_id) REFERENCES user_history(user_id, chapter_id) ON DELETE CASCADE
);

CREATE TRIGGER remember_previous_reader AFTER UPDATE OF reader_id ON user_history
WHEN OLD.reader_id IS NOT NEW.reader_id
BEGIN
    DELETE FROM previous_reader
    WHERE user_id = NEW.user_id AND chapter_id = NEW.chapter_id AND reader_id = NEW.reader_id;
    INSERT INTO previous_reader
    SELECT OLD.user_id, OLD.chapter_id, OLD.reader_id, OLD.save_sequence
    WHERE OLD.reader_id IS NOT NULL;
    DELETE FROM previous_reader WHERE rowid IN (
        SELECT rowid FROM previous_reader
        WHERE user_id = OLD.user_id AND chapter_id = OLD.chapter_id
        ORDER BY rowid DESC LIMIT -1 OFFSET 8
    );
END;
