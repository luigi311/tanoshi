-- New chapters of manga in a library, until they are announced.
CREATE TABLE new_chapter (
    chapter_id INTEGER PRIMARY KEY,
    FOREIGN KEY (chapter_id) REFERENCES chapter(id) ON DELETE CASCADE
);

-- Chapters to download that aren't in the queue yet, as the source still has
-- to list their pages.
CREATE TABLE download_request (
    chapter_id INTEGER PRIMARY KEY,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- In seconds since 1970.
    retry_at INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (chapter_id) REFERENCES chapter(id) ON DELETE CASCADE
);
