//! Bridges Jiff's [`Timestamp`] across `sqlx` `FromRow` derives and array bindings.
//!
//! `jiff-sqlx` wraps Jiff types for Postgres wire encoding and decoding, so required `FromRow`
//! fields use `#[sqlx(try_from = "jiff_sqlx::Timestamp")]` or `"jiff_sqlx::Date"` directly while
//! nullable timestamp fields use [`OptTimestamp`] because `From<Option<jiff_sqlx::T>>` cannot be
//! implemented for `Option<jiff::T>` outside `core`.

use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use sqlx::decode::Decode;
use sqlx::error::BoxDynError;
use sqlx::postgres::{PgTypeInfo, PgValueRef, Postgres};
use sqlx::types::Type;

/// Nullable `TIMESTAMPTZ` decoder converting into `Option<Timestamp>` via `#[sqlx(try_from = ...)]`.
#[derive(Debug)]
pub(crate) struct OptTimestamp(Option<jiff_sqlx::Timestamp>);

impl Type<Postgres> for OptTimestamp {
    fn type_info() -> PgTypeInfo {
        <Option<jiff_sqlx::Timestamp> as Type<Postgres>>::type_info()
    }

    fn compatible(ty: &PgTypeInfo) -> bool {
        <Option<jiff_sqlx::Timestamp> as Type<Postgres>>::compatible(ty)
    }
}

impl<'r> Decode<'r, Postgres> for OptTimestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        <Option<jiff_sqlx::Timestamp> as Decode<'r, Postgres>>::decode(value).map(Self)
    }
}

impl From<OptTimestamp> for Option<Timestamp> {
    fn from(value: OptTimestamp) -> Self {
        value.0.map(jiff_sqlx::Timestamp::to_jiff)
    }
}

/// Converts a slice of timestamps for binding as a Postgres `timestamptz[]` parameter.
pub(crate) fn timestamps(values: &[Timestamp]) -> Vec<jiff_sqlx::Timestamp> {
    values.iter().copied().map(ToSqlx::to_sqlx).collect()
}
