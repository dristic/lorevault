-- Before 002, the ReBAC create_resource callback stored lore-server's full
-- resource name ("<owner>/<repo>") as the repository name, so lookups by
-- (owner, name) never matched. Strip the owner's own prefix from those rows.
-- Rows whose prefix isn't the owner's username are left untouched for manual
-- review, as is any row whose stripped name would collide with an existing one.
-- (Exact substr comparison, not LIKE: LIKE is case-insensitive in SQLite and
-- treats '_', which usernames may contain, as a wildcard.)
UPDATE repositories
SET name = substr(name, length((SELECT username FROM users u WHERE u.id = repositories.owner_id)) + 2)
WHERE substr(name, 1, length((SELECT username FROM users u WHERE u.id = repositories.owner_id)) + 1)
      = (SELECT username FROM users u WHERE u.id = repositories.owner_id) || '/'
  AND NOT EXISTS (
      SELECT 1 FROM repositories other
      WHERE other.owner_id = repositories.owner_id
        AND other.name = substr(repositories.name, length((SELECT username FROM users u WHERE u.id = repositories.owner_id)) + 2)
  );
