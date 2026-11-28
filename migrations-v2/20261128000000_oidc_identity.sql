CREATE TABLE account_identity (
    issuer TEXT NOT NULL COLLATE NOCASE,
    subject TEXT NOT NULL COLLATE NOCASE,
    user_id TEXT NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    username TEXT NOT NULL,
    email TEXT,
    preferred_username TEXT,
    linked_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (issuer, subject)
) STRICT;
CREATE INDEX account_identity_user_idx ON account_identity(user_id);
