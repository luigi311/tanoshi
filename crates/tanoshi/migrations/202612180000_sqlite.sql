-- A deleted user's row id can be reused. Browser state and in-flight
-- tracker authorizations belong to the lifetime of one account.
ALTER TABLE user ADD COLUMN account_id INTEGER;
UPDATE user SET account_id = random();
CREATE UNIQUE INDEX idx_user_account_id ON user(account_id);
CREATE TRIGGER user_account_id AFTER INSERT ON user WHEN NEW.account_id IS NULL
BEGIN
    UPDATE user SET account_id = random() WHERE id = NEW.id;
END;

-- Order saves within one reader, independently of the device clock.
ALTER TABLE user_history ADD COLUMN reader_id INTEGER;
ALTER TABLE user_history ADD COLUMN save_sequence INTEGER;

-- A manual correction may take several seconds at the tracker. Keep the
-- highest chapter finished in that interval separately until it succeeds.
ALTER TABLE tracker_manga ADD COLUMN progress_during_change INTEGER;
CREATE INDEX idx_tracker_remote_entry ON tracker_manga(user_id, tracker, tracker_manga_id);
