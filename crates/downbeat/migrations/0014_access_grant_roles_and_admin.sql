-- Multi-role grants and hybrid console admin flag on `downbeat.access_grant`.
-- Additive (`breaking: false`) and re-runnable: keeps primary key `(subject_kind, subject)`
-- and stores `role = 'operator'` on admin rows so 0.10.0 builds resolve admins as operators.

ALTER TABLE downbeat.access_grant
    ADD COLUMN IF NOT EXISTS admin boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS extra_roles text[] NOT NULL DEFAULT '{}';

ALTER TABLE downbeat.access_grant DROP CONSTRAINT IF EXISTS access_grant_role_known;
ALTER TABLE downbeat.access_grant DROP CONSTRAINT IF EXISTS access_grant_role_named;
ALTER TABLE downbeat.access_grant ADD CONSTRAINT access_grant_role_named
    CHECK (role ~ '^[A-Za-z0-9_-]+$' AND role <> 'admin');

ALTER TABLE downbeat.access_grant DROP CONSTRAINT IF EXISTS access_grant_admin_is_operator_person;
ALTER TABLE downbeat.access_grant ADD CONSTRAINT access_grant_admin_is_operator_person
    CHECK (NOT admin OR (role = 'operator' AND subject_kind IN ('email', 'group')));

ALTER TABLE downbeat.access_grant DROP CONSTRAINT IF EXISTS access_grant_extra_roles_valid;
ALTER TABLE downbeat.access_grant ADD CONSTRAINT access_grant_extra_roles_valid
    CHECK (
        array_position(extra_roles, NULL) IS NULL
        AND (array_ndims(extra_roles) IS NULL OR array_ndims(extra_roles) = 1)
        AND NOT ('' = ANY(extra_roles))
        AND NOT (role = ANY(extra_roles))
        AND NOT ('admin' = ANY(extra_roles))
        AND cardinality(string_to_array(array_to_string(extra_roles, ','), ',')) = cardinality(extra_roles)
        AND array_to_string(extra_roles, ',') ~ '^([A-Za-z0-9_-]+(,[A-Za-z0-9_-]+)*)?$'
    );
