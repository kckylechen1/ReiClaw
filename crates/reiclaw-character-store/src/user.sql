PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS user_model_candidates (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                statement TEXT NOT NULL,
                semantic_key TEXT NOT NULL,
                scope TEXT NOT NULL DEFAULT 'global',
                evidence TEXT NOT NULL DEFAULT '[]',
                created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS user_model_revisions (
                id TEXT PRIMARY KEY,
                semantic_key TEXT NOT NULL,
                kind TEXT NOT NULL,
                statement TEXT NOT NULL,
                scope TEXT NOT NULL DEFAULT 'global',
                authority TEXT NOT NULL,
                supersedes TEXT,
                valid_from_unix INTEGER NOT NULL,
                valid_until_unix INTEGER,
                source_candidate TEXT,
                created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS user_model_review_receipts (
                id TEXT PRIMARY KEY,
                candidate_id TEXT NOT NULL,
                action TEXT NOT NULL,
                reviewer TEXT NOT NULL,
                note TEXT,
                at_unix INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_user_model_revisions_key_created_valid
                ON user_model_revisions (semantic_key, created_at_unix, valid_from_unix);
             CREATE INDEX IF NOT EXISTS idx_user_model_receipts_candidate
                ON user_model_review_receipts (candidate_id);
             CREATE INDEX IF NOT EXISTS idx_user_model_candidates_created_id
                ON user_model_candidates (created_at_unix, id);
