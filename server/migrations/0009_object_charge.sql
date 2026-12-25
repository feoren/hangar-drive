-- What an object counts for (ADR 0001, amendment 2026-12-25). sqlx records applied migrations,
-- so this file runs once per database; SQLite has no ADD COLUMN IF NOT EXISTS, as in 0002 to
-- 0004.
--
-- Before, an object counted its bytes only, while on the disk it takes at least one block of
-- 4 KiB and an inode: an account full of objects of a few hundred bytes took many times its
-- quota. Now an upload counts at least `usage::MIN_OBJECT_CHARGE` bytes.
--
-- The least charge is kept per row, and a row from before this migration keeps 0, so it counts
-- its size as it did when it was charged. Therefore no counter (accounts, folders,
-- device_pending, budget_minutes) changes here, no row is rewritten, no account is over its
-- quota because of the update, and an object always gives back exactly what it was charged.
ALTER TABLE objects ADD COLUMN min_charge INTEGER NOT NULL DEFAULT 0;

-- The one definition of the charge; every sum for quota, budget, retention cap and report reads
-- it. `size` stays the length of the file. Virtual: computed when read, nothing stored.
ALTER TABLE objects ADD COLUMN charged INTEGER
    GENERATED ALWAYS AS (MAX(size, min_charge)) VIRTUAL;

-- The triggers of 0004 with the charge in place of the size.
DROP TRIGGER objects_pending_insert;
DROP TRIGGER objects_pending_declare;
DROP TRIGGER objects_pending_delete;

CREATE TRIGGER objects_pending_insert AFTER INSERT ON objects
WHEN NEW.declared = 0 AND NEW.uploader IS NOT NULL
BEGIN
    INSERT INTO device_pending (account_pk, device, data_bytes, dir_bytes)
        SELECT f.account_pk, NEW.uploader,
               CASE WHEN NEW.kind <> 3 THEN NEW.charged ELSE 0 END,
               CASE WHEN NEW.kind = 3 THEN NEW.charged ELSE 0 END
        FROM folders f WHERE f.pk = NEW.folder_pk
    ON CONFLICT (account_pk, device) DO UPDATE SET
        data_bytes = data_bytes + excluded.data_bytes,
        dir_bytes = dir_bytes + excluded.dir_bytes;
END;

CREATE TRIGGER objects_pending_declare AFTER UPDATE OF declared ON objects
WHEN OLD.declared = 0 AND NEW.declared = 1 AND OLD.uploader IS NOT NULL
BEGIN
    UPDATE device_pending SET
        data_bytes = MAX(0, data_bytes - CASE WHEN OLD.kind <> 3 THEN OLD.charged ELSE 0 END),
        dir_bytes = MAX(0, dir_bytes - CASE WHEN OLD.kind = 3 THEN OLD.charged ELSE 0 END)
    WHERE account_pk = (SELECT account_pk FROM folders WHERE pk = OLD.folder_pk)
      AND device = OLD.uploader;
END;

CREATE TRIGGER objects_pending_delete AFTER DELETE ON objects
WHEN OLD.declared = 0 AND OLD.uploader IS NOT NULL
BEGIN
    UPDATE device_pending SET
        data_bytes = MAX(0, data_bytes - CASE WHEN OLD.kind <> 3 THEN OLD.charged ELSE 0 END),
        dir_bytes = MAX(0, dir_bytes - CASE WHEN OLD.kind = 3 THEN OLD.charged ELSE 0 END)
    WHERE account_pk = (SELECT account_pk FROM folders WHERE pk = OLD.folder_pk)
      AND device = OLD.uploader;
END;
