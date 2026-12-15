-- Image URLs used to be unique across the whole queue, so a page whose image
-- was already queued was skipped and its chapter finished without it. Identify
-- pages by their position in a chapter instead. SQLite can't drop a UNIQUE
-- constraint, so rebuild the table.
CREATE TABLE download_queue_new (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL,
    source_name TEXT NOT NULL,
    manga_id INTEGER NOT NULL,
    manga_title TEXT NOT NULL,
    chapter_id INTEGER NOT NULL,
    chapter_title TEXT NOT NULL,
    rank INTEGER NOT NULL,
    url TEXT NOT NULL,
    priority INTEGER NOT NULL,
    downloaded BOOLEAN NOT NULL DEFAULT false,
    date_added TIMESTAMP NOT NULL
);

-- Leave out pages of chapters that no longer exist.
INSERT INTO download_queue_new(
    id, source_id, source_name, manga_id, manga_title, chapter_id, chapter_title,
    rank, url, priority, downloaded, date_added
)
SELECT
    MIN(q.id), q.source_id, q.source_name, q.manga_id, q.manga_title, q.chapter_id, q.chapter_title,
    q.rank, q.url, q.priority, q.downloaded IS true, q.date_added
FROM download_queue q JOIN chapter c ON c.id = q.chapter_id
GROUP BY q.chapter_id, q.rank;

DROP TABLE download_queue;
ALTER TABLE download_queue_new RENAME TO download_queue;

CREATE UNIQUE INDEX idx_download_queue_chapter_rank ON download_queue(chapter_id, rank);

-- Match the worker's order.
CREATE INDEX idx_download_queue_order ON download_queue(
    priority, date_added, chapter_id, downloaded IS true, rank
);
