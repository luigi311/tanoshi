-- The last chapter read here that the tracker still has to be told about.
ALTER TABLE tracker_manga ADD COLUMN pending_progress INTEGER;
