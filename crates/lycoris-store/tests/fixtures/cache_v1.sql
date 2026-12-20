-- A cache database as schema version 1 (Lycoris 0.1.0) left it: the step-1 schema of
-- src/cache_db.rs verbatim, a few rows, and user_version 1. The migration test opens it.
    CREATE TABLE http_cache (
        url           TEXT    PRIMARY KEY,
        etag          TEXT,
        last_modified TEXT,
        fetched_at    INTEGER NOT NULL,  -- ms since the Unix epoch, like every time
        status        INTEGER NOT NULL,
        body          BLOB               -- zlib; NULL when only the validators matter
    );
    CREATE INDEX http_cache_by_age ON http_cache (fetched_at);
    CREATE TABLE sync_state (
        scope     TEXT    PRIMARY KEY,   -- such as 'pulls:open:<repo id>'
        cursor    TEXT,
        etag      TEXT,
        synced_at INTEGER NOT NULL
    );
    CREATE TABLE repos (
        id        INTEGER PRIMARY KEY,
        host      TEXT    NOT NULL,
        owner     TEXT    NOT NULL,
        name      TEXT    NOT NULL,
        node_id   TEXT,
        json      TEXT    NOT NULL,
        synced_at INTEGER NOT NULL,
        UNIQUE (host, owner, name)
    );
    CREATE TABLE pulls (
        repo_id          INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        number           INTEGER NOT NULL,
        node_id          TEXT,
        state            TEXT    NOT NULL,
        is_draft         INTEGER NOT NULL,
        title            TEXT    NOT NULL,
        author           TEXT,
        head_ref         TEXT,
        head_oid         TEXT,
        updated_at       INTEGER NOT NULL,
        review_decision  TEXT,
        checks_state     TEXT,
        list_json        TEXT    NOT NULL,
        detail_json      TEXT,
        detail_synced_at INTEGER,
        PRIMARY KEY (repo_id, number)
    );
    CREATE INDEX pulls_by_updated ON pulls (repo_id, state, updated_at DESC);
    CREATE INDEX pulls_by_head ON pulls (repo_id, head_ref);
    CREATE TABLE check_runs (
        repo_id  INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        head_oid TEXT    NOT NULL,
        id       INTEGER NOT NULL,
        json     TEXT    NOT NULL,
        PRIMARY KEY (repo_id, id)
    );
    CREATE INDEX check_runs_by_head ON check_runs (repo_id, head_oid);
    CREATE VIRTUAL TABLE search_fts USING fts5 (
        host UNINDEXED, kind UNINDEXED, repo, number UNINDEXED, title, body,
        tokenize = 'unicode61'
    );

INSERT INTO http_cache (url, etag, last_modified, fetched_at, status, body)
VALUES ('https://api.github.com/repos/octo/a/pulls?state=open', 'W/"v1"', NULL, 1765000000000, 200, NULL);
INSERT INTO sync_state (scope, cursor, etag, synced_at)
VALUES ('https://api.github.com/repos/octo/a/pulls#open', 'Y3Vyc29y', 'W/"p1"', 1765000000000);
INSERT INTO repos (id, host, owner, name, node_id, json, synced_at)
VALUES (1, 'github.com', 'octo', 'a', 'R_a', '{"name":"a"}', 1765000000000);
INSERT INTO pulls (repo_id, number, node_id, state, is_draft, title, author, head_ref, head_oid,
                   updated_at, review_decision, checks_state, list_json, detail_json, detail_synced_at)
VALUES (1, 7, 'PR_7', 'open', 0, 'Spin the widget', 'octo', 'feature', '0123abcd',
        1765000000000, NULL, 'SUCCESS', '{"number":7}', NULL, NULL);
PRAGMA user_version = 1;
