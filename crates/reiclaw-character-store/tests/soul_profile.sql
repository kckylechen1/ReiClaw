PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS soul_revisions (
                agent TEXT NOT NULL,
                layer TEXT NOT NULL,
                revision INTEGER NOT NULL,
                source TEXT NOT NULL,
                body TEXT NOT NULL,
                rolled_back_from INTEGER,
                proposal_id INTEGER,
                created_at_unix INTEGER NOT NULL,
                PRIMARY KEY (agent, layer, revision)
             );
             CREATE TRIGGER IF NOT EXISTS soul_revisions_no_update
                BEFORE UPDATE ON soul_revisions
                BEGIN SELECT RAISE(ABORT, 'soul revisions are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_revisions_no_delete
                BEFORE DELETE ON soul_revisions
                BEGIN SELECT RAISE(ABORT, 'soul revisions are append-only'); END;
             CREATE TABLE IF NOT EXISTS soul_tone_exemplar_revisions (
                agent TEXT NOT NULL,
                revision INTEGER NOT NULL,
                source TEXT NOT NULL CHECK (source = 'owner'),
                body TEXT NOT NULL,
                rolled_back_from INTEGER,
                proposal_id INTEGER CHECK (proposal_id IS NULL),
                created_at_unix INTEGER NOT NULL,
                PRIMARY KEY (agent, revision)
             );
             CREATE TRIGGER IF NOT EXISTS soul_tone_exemplar_revisions_no_update
                BEFORE UPDATE ON soul_tone_exemplar_revisions
                BEGIN SELECT RAISE(ABORT, 'soul tone exemplar revisions are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_tone_exemplar_revisions_no_delete
                BEFORE DELETE ON soul_tone_exemplar_revisions
                BEGIN SELECT RAISE(ABORT, 'soul tone exemplar revisions are append-only'); END;
             CREATE TABLE IF NOT EXISTS soul_proposals (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL,
                layer TEXT NOT NULL,
                proposal TEXT NOT NULL,
                rationale TEXT NOT NULL,
                trait_key TEXT,
                level TEXT,
                growth_kind TEXT,
                retire_index INTEGER,
                target_revision INTEGER,
                target_kind TEXT,
                target_text TEXT,
                session_ref TEXT,
                created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS soul_proposal_resolutions (
                proposal_id INTEGER PRIMARY KEY REFERENCES soul_proposals(id),
                resolution TEXT NOT NULL,
                note TEXT,
                resolved_at_unix INTEGER NOT NULL
             );
             CREATE TRIGGER IF NOT EXISTS soul_proposals_no_update
                BEFORE UPDATE ON soul_proposals
                BEGIN SELECT RAISE(ABORT, 'soul proposals are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_proposals_no_delete
                BEFORE DELETE ON soul_proposals
                BEGIN SELECT RAISE(ABORT, 'soul proposals are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_proposal_resolutions_no_update
                BEFORE UPDATE ON soul_proposal_resolutions
                BEGIN SELECT RAISE(ABORT, 'soul proposal resolutions are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_proposal_resolutions_no_delete
                BEFORE DELETE ON soul_proposal_resolutions
                BEGIN SELECT RAISE(ABORT, 'soul proposal resolutions are append-only'); END;
             CREATE TABLE IF NOT EXISTS soul_reflections (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL,
                period_from_unix INTEGER NOT NULL,
                messages_read INTEGER NOT NULL,
                proposals_created INTEGER NOT NULL,
                user_model_candidates_created INTEGER NOT NULL DEFAULT 0,
                outcome TEXT NOT NULL,
                ran_at_unix INTEGER NOT NULL,
                drift_json TEXT
             );
             CREATE TRIGGER IF NOT EXISTS soul_reflections_no_update
                BEFORE UPDATE ON soul_reflections
                BEGIN SELECT RAISE(ABORT, 'soul reflections are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_reflections_no_delete
                BEFORE DELETE ON soul_reflections
                BEGIN SELECT RAISE(ABORT, 'soul reflections are append-only'); END;
             CREATE TABLE IF NOT EXISTS soul_anchors (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL,
                tone_revision_id INTEGER,
                story_revision_id INTEGER,
                set_at_unix INTEGER NOT NULL,
                source TEXT NOT NULL
             );
             CREATE TRIGGER IF NOT EXISTS soul_anchors_no_update
                BEFORE UPDATE ON soul_anchors
                BEGIN SELECT RAISE(ABORT, 'soul anchors are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS soul_anchors_no_delete
                BEFORE DELETE ON soul_anchors
                BEGIN SELECT RAISE(ABORT, 'soul anchors are append-only'); END;
             CREATE INDEX IF NOT EXISTS idx_soul_proposals_agent
                ON soul_proposals (agent);
             CREATE INDEX IF NOT EXISTS idx_soul_reflections_agent
                ON soul_reflections (agent);
             CREATE INDEX IF NOT EXISTS idx_soul_anchors_agent
                ON soul_anchors (agent);
