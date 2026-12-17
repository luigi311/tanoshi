-- Count every failure of a page, not only the ones that aren't images. Its
-- chapter then gets a request, which keeps it from being downloaded until the
-- source has listed the pages again.
DROP INDEX idx_download_queue_failures;
ALTER TABLE download_queue RENAME COLUMN validation_failures TO failures;

-- Why the last attempt failed.
ALTER TABLE download_request ADD COLUMN error TEXT;
