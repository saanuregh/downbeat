//! Bridges Jiff's [`Timestamp`] across `sqlx` `FromRow` derives and array bindings.
//!
//! `jiff-sqlx` wraps Jiff types for Postgres wire encoding and decoding, so required `FromRow`
//! fields use `#[sqlx(try_from = "jiff_sqlx::Timestamp")]` or `"jiff_sqlx::Date"` directly while
//! nullable timestamp fields use [`OptTimestamp`] because `From<Option<jiff_sqlx::T>>` cannot be
//! implemented for `Option<jiff::T>` outside `core`.

use jiff::Timestamp;
use jiff::civil::Date;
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

/// Nullable `DATE` decoder converting into `Option<Date>` via `#[sqlx(try_from = ...)]`.
#[derive(Debug)]
pub(crate) struct OptDate(Option<jiff_sqlx::Date>);

impl Type<Postgres> for OptDate {
    fn type_info() -> PgTypeInfo {
        <Option<jiff_sqlx::Date> as Type<Postgres>>::type_info()
    }

    fn compatible(ty: &PgTypeInfo) -> bool {
        <Option<jiff_sqlx::Date> as Type<Postgres>>::compatible(ty)
    }
}

impl<'r> Decode<'r, Postgres> for OptDate {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        <Option<jiff_sqlx::Date> as Decode<'r, Postgres>>::decode(value).map(Self)
    }
}

impl From<OptDate> for Option<Date> {
    fn from(value: OptDate) -> Self {
        value.0.map(jiff_sqlx::Date::to_jiff)
    }
}

/// Converts a slice of dates for binding as a Postgres `date[]` parameter.
pub(crate) fn dates(values: &[Date]) -> Vec<jiff_sqlx::Date> {
    values.iter().copied().map(ToSqlx::to_sqlx).collect()
}

/// Converts a slice of timestamps for binding as a Postgres `timestamptz[]` parameter.
pub(crate) fn timestamps(values: &[Timestamp]) -> Vec<jiff_sqlx::Timestamp> {
    values.iter().copied().map(ToSqlx::to_sqlx).collect()
}
