-- When the source stopped listing the chapter, or NULL while it is listed.
-- Such chapters are kept for their reading history and downloads.
ALTER TABLE chapter ADD COLUMN removed_at TIMESTAMP;
