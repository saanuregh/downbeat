//! When each run really held its turn, so a test can tell whether two runs held one at once.
//!
//! A run's stored `started_at` and `finished_at` cannot show that. Each is the time its transaction
//! began, so a run can store a start from just before the earlier run's finish and still take the
//! turn only after it.

use sqlx::PgPool;
use uuid::Uuid;

/// Records, from now on, when each run takes its turn and when it gives it up.
pub(super) async fn record(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE public.held_turn (
             run_id uuid PRIMARY KEY, turn_key text, taken_at timestamptz, given_up_at timestamptz);
         CREATE FUNCTION public.turn_taken() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN
             INSERT INTO public.held_turn VALUES (NEW.run_id, NEW.turn_key, clock_timestamp());
             RETURN NULL;
           END $$;
         CREATE FUNCTION public.turn_given_up() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN
             UPDATE public.held_turn SET given_up_at = clock_timestamp() WHERE run_id = OLD.run_id;
             RETURN NULL;
           END $$;
         -- An AFTER trigger fires once the `run_turn` index has let the run take the turn.
         CREATE TRIGGER turn_taken AFTER UPDATE ON downbeat.run
            FOR EACH ROW WHEN (OLD.calls = 0 AND NEW.calls > 0) EXECUTE FUNCTION public.turn_taken();
         CREATE TRIGGER turn_given_up AFTER DELETE ON downbeat.run
            FOR EACH ROW EXECUTE FUNCTION public.turn_given_up();",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// How many runs have held a turn and given it up, after checking that no two held one at once.
pub(super) async fn count_without_overlap(pool: &PgPool) -> i64 {
    let overlaps: Vec<(String, Uuid, Uuid)> = sqlx::query_as(
        "SELECT turn_key, a.run_id, b.run_id FROM public.held_turn a JOIN public.held_turn b USING (turn_key)
          WHERE a.run_id < b.run_id AND a.taken_at < b.given_up_at AND b.taken_at < a.given_up_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(overlaps.is_empty(), "two runs held one turn at once: {overlaps:?}");
    sqlx::query_scalar("SELECT count(*) FROM public.held_turn WHERE given_up_at IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}
