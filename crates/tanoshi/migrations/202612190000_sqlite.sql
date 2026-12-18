-- The source ID of each local folder, so that it doesn't change when the
-- folders are listed in another order. Folders that aren't listed any more
-- keep theirs in case they come back.
CREATE TABLE local_source (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE
);
