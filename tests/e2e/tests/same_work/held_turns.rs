//! When each run really held its turn and each of its tries, so a test can tell whether two runs held
//! one at once.
//!
//! A run's stored times cannot show that. Each is the time its transaction began, so a run can store
//! a start from just before the earlier run's finish and still take the turn only after it.

use sqlx::PgPool;
use uuid::Uuid;

/// Records, from now on, when each run takes and gives up its turn, and each of its tries.
pub(super) async fn record(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE public.held (
             run_id uuid, rule text, key text, taken_at timestamptz DEFAULT clock_timestamp(), given_up_at timestamptz);
         CREATE FUNCTION public.taken() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN
             INSERT INTO public.held (run_id, rule, key) VALUES (NEW.run_id, TG_ARGV[0],
               CASE TG_ARGV[0] WHEN 'turn' THEN NEW.turn_key ELSE NEW.task_name || NEW.input_hash END);
             RETURN NULL;
           END $$;
         CREATE FUNCTION public.given_up() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN
             UPDATE public.held SET given_up_at = clock_timestamp()
              WHERE run_id = OLD.run_id AND given_up_at IS NULL AND (NEW.finished_at IS NOT NULL OR rule = 'try');
             RETURN NULL;
           END $$;
         -- An AFTER trigger fires once the unique index has let the run take the turn or the try.
         CREATE TRIGGER turn_taken AFTER UPDATE ON downbeat.run
            FOR EACH ROW WHEN (OLD.calls = 0 AND NEW.calls > 0) EXECUTE FUNCTION public.taken('turn');
         CREATE TRIGGER try_taken AFTER UPDATE ON downbeat.run
            FOR EACH ROW WHEN (OLD.function_started_at IS NULL AND NEW.function_started_at IS NOT NULL)
            EXECUTE FUNCTION public.taken('try');
         CREATE TRIGGER try_given_up AFTER UPDATE ON downbeat.run
            FOR EACH ROW WHEN (OLD.function_started_at IS NOT NULL AND NEW.function_started_at IS NULL)
            EXECUTE FUNCTION public.given_up();
         CREATE TRIGGER run_ended AFTER UPDATE ON downbeat.run
            FOR EACH ROW WHEN (OLD.finished_at IS NULL AND NEW.finished_at IS NOT NULL)
            EXECUTE FUNCTION public.given_up();",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// How many runs have held a turn and given it up, after checking that no two runs held one turn, or
/// one try, at once.
pub(super) async fn count_without_overlap(pool: &PgPool) -> i64 {
    let overlaps: Vec<(String, String, Uuid, Uuid)> = sqlx::query_as(
        "SELECT rule, key, a.run_id, b.run_id FROM public.held a JOIN public.held b USING (rule, key)
          WHERE a.run_id < b.run_id AND a.taken_at < b.given_up_at AND b.taken_at < a.given_up_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(overlaps.is_empty(), "two runs held one turn or try at once: {overlaps:?}");
    sqlx::query_scalar("SELECT count(*) FROM public.held WHERE rule = 'turn' AND given_up_at IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}
