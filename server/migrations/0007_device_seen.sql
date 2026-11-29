-- Last seen per device (ADR 0001, amendment 2026-11-29 "last seen per device"). sqlx records
-- applied migrations, so this file runs once per database; IF NOT EXISTS keeps it harmless on a
-- database that already holds the table.
--
-- The start of the UTC hour of the device's last admitted call with a session, so the device
-- list can say "last seen ... ago" and hint at a device not seen for long. Only the display
-- reads it. The value is rounded down to the hour and written at most once per hour and device
-- (service/devices.rs): no address, no user agent, no exact time, and no write per call.
--
-- A device is an account and a device ID, as in `sessions`. The row goes with the device's
-- removal (service/devicelog.rs) and with the account (ON DELETE CASCADE). The primary key is
-- both the lookup of the session check, which joins it, and the account's list.
CREATE TABLE IF NOT EXISTS device_seen (
    account_pk  INTEGER NOT NULL REFERENCES accounts (pk) ON DELETE CASCADE,
    device      BLOB    NOT NULL,
    seen_ms     INTEGER NOT NULL CHECK (seen_ms >= 0),
    PRIMARY KEY (account_pk, device)
) STRICT, WITHOUT ROWID;
