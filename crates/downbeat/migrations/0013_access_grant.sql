-- Database-backed viewer/operator role grants, read when `DOWNBEAT_DATABASE_ROLES=true`
-- and managed with `<binary> access grant | revoke | list`.

CREATE TABLE IF NOT EXISTS downbeat.access_grant (
    subject_kind text NOT NULL,
    subject      text NOT NULL,
    role         text NOT NULL,
    note         text NOT NULL DEFAULT '',
    granted_at   timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT access_grant_pk PRIMARY KEY (subject_kind, subject),
    CONSTRAINT access_grant_subject_kind_known CHECK (subject_kind IN ('email', 'domain', 'group', 'key')),
    CONSTRAINT access_grant_subject_non_empty CHECK (subject <> ''),
    CONSTRAINT access_grant_role_known CHECK (role IN ('viewer', 'operator'))
);
