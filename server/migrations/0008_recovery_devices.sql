-- Recovery devices of every account, to find an account from its recovery code alone (ADR 0001,
-- amendment 2026-12-15 "recovery with the server address and the code"). sqlx records applied
-- migrations, so this file runs once per database; IF NOT EXISTS keeps it harmless on a
-- database that already holds the table.
--
-- `POST /recovery/find` is asked for a device only who holds the code (or the account's log)
-- can know. The rows are copies of what the device log says: written with the log entry that
-- lists the device, in its transaction (service/recovery.rs), and filled from the stored logs at
-- the first start with this table. A row stays when its device is removed, so a used code can be
-- named as such, and goes with the account.
--
-- The search asks for the device ID and its signing key. The ID alone would not do: it is public
-- in its account's log, so another account can list a copy of it. The key cannot be copied, since
-- the log admits it only with a proof of possession made for that account.
CREATE TABLE IF NOT EXISTS recovery_devices (
    pk          INTEGER PRIMARY KEY,
    device      BLOB    NOT NULL CHECK (length(device) = 16),
    sign_key    BLOB    NOT NULL CHECK (length(sign_key) = 32),
    account_pk  INTEGER NOT NULL REFERENCES accounts (pk) ON DELETE CASCADE,
    -- The tag of the device's recovery sheet, written once by the device that issued the code. Not
    -- secret: without the code it proves and tells nothing.
    tag         BLOB    CHECK (tag IS NULL OR length(tag) = 16),
    -- Also the index of the lookup by device and key. Deleting an account, the only query by account
    -- alone, is a rare admin command over a table of a few rows per account.
    UNIQUE (device, sign_key, account_pk)
) STRICT;
