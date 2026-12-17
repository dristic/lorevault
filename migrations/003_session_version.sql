-- Every login token carries the version its user had when it was issued, and
-- stops working once they differ. Changing a password bumps it. Tokens from
-- before this migration have no version, which counts as 0.
ALTER TABLE users ADD COLUMN session_version INTEGER NOT NULL DEFAULT 0;
