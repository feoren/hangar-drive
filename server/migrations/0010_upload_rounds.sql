-- Early release of uploads left without a commit (ADR 0001, amendment 2026-12-25 "leftover
-- uploads go early"). sqlx records applied migrations, so this file runs once per database;
-- SQLite has no ADD COLUMN IF NOT EXISTS, as in 0002 to 0004. Additive: no row is rewritten.
--
-- The upload round of a device in a folder. The device's release call raises it once its queue
-- is empty; an upload the server confirms to its device again after that belongs to the new
-- round and stays.
CREATE TABLE upload_rounds (
    folder_pk INTEGER NOT NULL REFERENCES folders (pk) ON DELETE CASCADE,
    device    BLOB    NOT NULL,
    round     INTEGER NOT NULL,
    -- When the newest upload a release removed had arrived. It still shows that the device was at
    -- work, which keeps its unfinished uploads in other folders (`retention::IDLE_MS`).
    active_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (folder_pk, device)
) STRICT, WITHOUT ROWID;

-- The round of its uploader in which an object without a commit was last confirmed as held.
ALTER TABLE objects ADD COLUMN upload_round INTEGER NOT NULL DEFAULT 0;

-- Whether another device than the uploader may count on this object: the server told it that it
-- holds the object, so that device never uploads it itself. Unknown for rows from before this
-- migration, so they count as shared and stay until the garbage collection takes them. Uploads
-- from now on start with 0.
ALTER TABLE objects ADD COLUMN shared INTEGER NOT NULL DEFAULT 1;

-- What a release may delete: one device's own uploads in one folder, by round. The second step
-- looks for them under the write lock; without this index it read every upload without a commit in
-- the folder, also those of other devices and of the current round. Partial, so it holds only
-- uploads waiting for their commit and none of the rows from before.
CREATE INDEX objects_leftover ON objects (folder_pk, uploader, upload_round)
    WHERE declared = 0 AND shared = 0;
