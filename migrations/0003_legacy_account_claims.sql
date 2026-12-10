-- Phase 2: legacy account claims.
--
-- Binds one legacy upstream username to the Arxide user that the trusted
-- (issuer, subject) mapping resolved to. The binding is what makes a re-run
-- skip already migrated personal data and what rejects a re-binding attempt.
--
-- Forward-only migration: never edit a released file.

CREATE TABLE legacy_account_claims (
    claim_id        INTEGER PRIMARY KEY,
    legacy_username TEXT    NOT NULL UNIQUE,
    user_id         INTEGER NOT NULL REFERENCES users (user_id) ON DELETE CASCADE,
    claimed_at      INTEGER NOT NULL
) STRICT;

-- One legacy account per Arxide user: two legacy usernames must never claim
-- the same identity.
CREATE UNIQUE INDEX legacy_account_claims_user_idx ON legacy_account_claims (user_id);
