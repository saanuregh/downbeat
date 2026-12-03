//! Used tokens: the `jti` of every changing request, until its token expires, so none is used twice.

use sqlx::PgPool;

/// Records a token's first use; false when it was used before. It is kept until its expiry, plus
/// the leeway a token's times get and a second.
pub(crate) async fn first_use(pool: &PgPool, caller: &str, jti: &str, expires: i64, leeway: i64) -> sqlx::Result<bool> {
    Ok(sqlx::query_scalar(
        "INSERT INTO downbeat.used_token (caller, jti, expires_at) VALUES ($1, $2, to_timestamp($3::bigint + $4::bigint + 1))
             ON CONFLICT DO NOTHING RETURNING true",
    )
    .bind(caller)
    .bind(jti)
    .bind(expires)
    .bind(leeway)
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}
