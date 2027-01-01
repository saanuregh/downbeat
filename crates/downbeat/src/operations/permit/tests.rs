use std::sync::Arc;

use jiff::civil::date;
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use super::*;
use crate::access::{Access, AccessArea, Action, Actions};
use crate::definition::Definition;
use crate::operations::{Acted, Actor, Error, Mode, Operations, backfills, chains, overrides, pauses, runs, start};
use crate::registry::Registry;
use crate::rpc::types::{
    BackfillRequest, MarkSucceededRequest, OverrideRequest, PauseKind, PauseRequest, StartRequest, Started,
};
use crate::schedule::daily_at;
use crate::task::Queue;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const INVOICING: AccessArea = AccessArea::named("invoicing");
const FINANCE: AccessArea = AccessArea::named("finance");
const GHOST: AccessArea = AccessArea::named("ghost");
const FAST: Queue = Queue::named("fast");

stub_tasks! {
    pay_root: () => (),
    pay_child: () => (),
    inv_root: () => (),
    inv_after_pay: () => (),
    unscoped_task: () => (),
}

fn test_registry() -> Arc<Registry> {
    let definition = Definition::new("UTC")
        .pipeline("payments_pipe", |p| {
            p.task(pay_root).queue(FAST).schedule(daily_at([crate::time!("09:00")]));
            p.task(pay_child).after(pay_root);
            // Declared after tasks to exercise order-independence as well.
            p.access_area(PAYMENTS);
        })
        .pipeline("invoicing_pipe", |p| {
            p.access_area(INVOICING);
            p.task(inv_root).schedule(daily_at([crate::time!("10:00")]));
            p.task(inv_after_pay).after(pay_root).access_area(FINANCE);
        })
        .pipeline("plain", |p| {
            p.task(unscoped_task).schedule(daily_at([crate::time!("11:00")]));
        });
    Arc::new(Registry::build(definition).expect("valid test registry"))
}

fn client(name: &str, access: Access) -> Permit {
    Permit::new(Actor::Client { name: name.to_owned() }, access)
}

#[test]
fn admin_permission() {
    let groups = vec!["platform".to_owned(), "admins".to_owned()];

    #[cfg(feature = "console")]
    {
        let person_admin = Permit::new(Actor::Person { email: "maya@example.com".to_owned() }, Access::admin());
        let proof = person_admin.allowed_manage_access(&groups).expect("console admin should succeed");
        assert_eq!(proof.actor_email(), "maya@example.com");
        let who = proof.who();
        assert_eq!(who.email(), Some("maya@example.com"));
        assert_eq!(who.groups(), &["platform", "admins"]);

        for access in [Access::operator(), Access::viewer(), Access::none()] {
            let permit = Permit::new(Actor::Person { email: "bob@example.com".to_owned() }, access);
            assert!(matches!(permit.allowed_manage_access(&groups), Err(Error::Forbidden(_))));
        }
    }

    // Non-person actors (RPC clients, InApp) cannot obtain AdminPermission even with Access::admin().
    let rpc_admin = Permit::new(Actor::Client { name: "bot".to_owned() }, Access::admin());
    assert!(matches!(rpc_admin.allowed_manage_access(&groups), Err(Error::Forbidden(_))));

    let in_app_admin = Permit::new(Actor::InApp { name: "web".to_owned() }, Access::admin());
    assert!(matches!(in_app_admin.allowed_manage_access(&groups), Err(Error::Forbidden(_))));
}

#[test]
fn permission_scopes_and_actor_metadata() {
    let rpc = Permit::unrestricted(Actor::Client { name: "ci".to_owned() }).allowed_everywhere(Action::Start).unwrap();
    assert_eq!(rpc.audit_name(), "ci");
    assert_eq!(rpc.started_by(), StartedBy::Client);
    assert_eq!(rpc.idempotency_scope(), "ci/ci");

    let in_app = Permit::trusted(Actor::InApp { name: "web".to_owned() }).allowed_everywhere(Action::Start).unwrap();
    assert_eq!(in_app.audit_name(), "web");
    assert_eq!(in_app.started_by(), StartedBy::Client);
    assert_eq!(in_app.idempotency_scope(), "web");

    #[cfg(feature = "console")]
    {
        let person = Permit::unrestricted(Actor::Person { email: "asha@example.com".to_owned() })
            .allowed_everywhere(Action::Start)
            .unwrap();
        assert_eq!(person.audit_name(), "asha@example.com");
        assert_eq!(person.started_by(), StartedBy::Person);
        assert_eq!(person.idempotency_scope(), "console/asha@example.com");
    }
}

#[test]
fn permit_checks_areas_removed_targets_and_refusal_messages() {
    let registry = test_registry();

    let pay_viewer = client("pay-ops", Access::viewer().allow_in(PAYMENTS, [Action::Start, Action::Pause]));
    assert!(pay_viewer.may_on_task(&registry, Action::Start, "pay_root"));
    assert!(pay_viewer.may_on_schedule(&registry, Action::Start, "pay_root"));
    assert!(!pay_viewer.may_on_task(&registry, Action::Start, "inv_root"));
    assert!(!pay_viewer.may_on_task(&registry, Action::Start, "unscoped_task"));
    assert!(!pay_viewer.may_on_task(&registry, Action::Start, "removed_task"));
    assert!(pay_viewer.allowed_on_pause(&registry, Action::Pause, PauseKind::Queue, "fast").is_err());
    assert!(pay_viewer.allowed_on_pause(&registry, Action::Pause, PauseKind::All, PauseKind::EVERYTHING).is_err());

    // Viewer gets required areas and held areas.
    let err = pay_viewer.allowed_on_task(&registry, Action::Start, "inv_after_pay").unwrap_err();
    let Error::Forbidden(msg) = err else { panic!("expected Forbidden, got {err:?}") };
    assert!(msg.contains("`finance`, `invoicing`"), "{msg}");
    assert!(msg.contains("only in `payments`"), "{msg}");
    assert!(!msg.contains("not attached"), "{msg}");

    // Viewer holding an unattached area gets the unattached note.
    let ghost_viewer = client("ghost-ops", Access::viewer().allow_in(GHOST, Action::Start));
    let Error::Forbidden(msg) = ghost_viewer.allowed_on_task(&registry, Action::Start, "pay_root").unwrap_err() else {
        panic!("expected Forbidden");
    };
    assert!(msg.contains("`payments`") && msg.contains("`ghost`"), "{msg}");
    assert!(msg.contains("not attached to any task in this definition"), "{msg}");

    // Unscoped and removed tasks require `everywhere`.
    let Error::Forbidden(unscoped_msg) =
        pay_viewer.allowed_on_task(&registry, Action::Start, "unscoped_task").unwrap_err()
    else {
        panic!("expected Forbidden");
    };
    assert!(unscoped_msg.contains("everywhere"), "{unscoped_msg}");
    let Error::Forbidden(removed_msg) = pay_viewer.allowed_on_task(&registry, Action::Start, "gone_task").unwrap_err()
    else {
        panic!("expected Forbidden");
    };
    assert!(removed_msg.contains("removed task `gone_task`") && removed_msg.contains("everywhere"), "{removed_msg}");

    // Write-only caller gets generic refusal omitting all area and target names.
    let write_only = client("bot", Access::none().allow_in(PAYMENTS, Action::Start));
    for err in [
        write_only.allowed_on_task(&registry, Action::Start, "inv_root").unwrap_err(),
        write_only.allowed_on_task(&registry, Action::Start, "gone_task").unwrap_err(),
        write_only.allowed_on_schedule(&registry, Action::Start, "gone_sched").unwrap_err(),
        write_only.allowed_everywhere(Action::Start).unwrap_err(),
        write_only.missing_target(Action::Start, || Error::NotFound("no such task".to_owned())),
    ] {
        let Error::Forbidden(msg) = err else { panic!("expected Forbidden, got {err:?}") };
        assert_eq!(msg, "not allowed to perform `start`");
        assert!(!msg.contains("payments") && !msg.contains("invoicing") && !msg.contains("gone"), "{msg}");
    }

    // Viewer and write-only-everywhere callers receive NotFound from missing_target.
    assert!(matches!(
        pay_viewer.missing_target(Action::Start, || Error::NotFound("missing".to_owned())),
        Error::NotFound(_)
    ));
    let write_everywhere = client("global-bot", Access::none().allow_everywhere(Action::Start));
    assert!(matches!(
        write_everywhere.missing_target(Action::Start, || Error::NotFound("missing".to_owned())),
        Error::NotFound(_)
    ));
}

/// Isolated throwaway database for operations-level authorization tests.
struct TempDb {
    base_url: String,
    name: String,
    pool: PgPool,
}

impl TempDb {
    async fn fresh() -> TempDb {
        let base_url = std::env::var("TESTS_DATABASE_URL")
            .expect("TESTS_DATABASE_URL is not set; run tests with `mise run test-rust`");
        let name = format!("ops_permit_{}", Uuid::new_v4().simple());
        let mut admin = PgConnection::connect(&base_url).await.expect("connect admin db");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .expect("create temp database");
        let _ = admin.close().await;
        let url = base_url.replacen("/postgres", &format!("/{name}"), 1);
        crate::migrate(url.as_str()).await.expect("migrate temp database");
        let pool = PgPool::connect(&url).await.expect("connect temp database");
        TempDb { base_url, name, pool }
    }

    async fn audit_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
            .fetch_one(&self.pool)
            .await
            .expect("count audit")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let base_url = self.base_url.clone();
        let statement = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(async {
                    if let Ok(mut admin) = PgConnection::connect(&base_url).await {
                        let _ = sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&mut admin).await;
                        let _ = admin.close().await;
                    }
                });
            }
        });
    }
}

async fn seed_run(pool: &PgPool, pipeline: &str, first_task: &str, task_name: &str, status: &str) -> (Uuid, Uuid) {
    let chain_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let finished_at = if status == "queued" || status == "running" { None } else { Some("now()") };
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, $2, $3)")
        .bind(chain_id)
        .bind(pipeline)
        .bind(first_task)
        .execute(pool)
        .await
        .unwrap();
    let sql = format!(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, finished_at, for_date)
         VALUES ($1, $2, 'default', 0, now(), 'client', $3, 'null'::jsonb, md5($1::text),
                 $2 || '@' || CURRENT_DATE || ':' || md5($1::text), $4, 'seeded', {}, CURRENT_DATE)",
        finished_at.unwrap_or("NULL")
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(task_name)
        .bind(chain_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
    (chain_id, run_id)
}

fn assert_forbidden<T: std::fmt::Debug>(res: Result<T, Error>, context: &str) -> String {
    match res {
        Err(Error::Forbidden(msg)) => msg,
        other => panic!("{context}: expected Forbidden, got {other:?}"),
    }
}

struct SeededTargets {
    inv_chain: Uuid,
    inv_queued: Uuid,
    inv_failed: Uuid,
    backfill_id: i64,
    override_id: i64,
}

async fn assert_all_operations_forbidden(ops: &Operations, label: &str, permit: &Permit, targets: &SeededTargets) {
    let bf = BackfillRequest::new("inv_root", date(2030, 1, 1), date(2030, 1, 2));
    let held = PauseRequest::new("m").until_resumed();
    assert_forbidden(
        start::start(ops, permit, Mode::Apply, "inv_root", &StartRequest::default(), None).await,
        &format!("{label} start"),
    );
    assert_forbidden(
        start::start_schedule(ops, permit, Mode::Apply, "inv_root", &StartRequest::default(), None).await,
        &format!("{label} start_schedule"),
    );
    assert_forbidden(
        runs::cancel_run(ops, permit, Mode::Apply, targets.inv_queued).await,
        &format!("{label} cancel_run"),
    );
    assert_forbidden(runs::retry(ops, permit, Mode::Apply, targets.inv_failed).await, &format!("{label} retry"));
    assert_forbidden(
        runs::mark_succeeded(ops, permit, Mode::Apply, targets.inv_failed, MarkSucceededRequest::new("")).await,
        &format!("{label} mark_succeeded empty note"),
    );
    assert_forbidden(runs::check_now(ops, permit, targets.inv_queued).await, &format!("{label} check_now"));
    assert_forbidden(
        chains::cancel_chain(ops, permit, Mode::Apply, targets.inv_chain).await,
        &format!("{label} cancel_chain"),
    );
    assert_forbidden(backfills::plan_backfill(ops, permit, &bf).await, &format!("{label} plan_backfill"));
    assert_forbidden(backfills::start_backfill(ops, permit, Mode::Apply, bf).await, &format!("{label} start_backfill"));
    assert_forbidden(
        backfills::cancel_backfill(ops, permit, targets.backfill_id).await,
        &format!("{label} cancel_backfill"),
    );
    assert_forbidden(
        pauses::pause(ops, permit, Mode::Apply, PauseKind::Task, "inv_root", PauseRequest::new("")).await,
        &format!("{label} pause task empty note"),
    );
    assert_forbidden(
        pauses::pause(ops, permit, Mode::Apply, PauseKind::Queue, "fast", held.clone()).await,
        &format!("{label} pause queue"),
    );
    assert_forbidden(
        pauses::pause(ops, permit, Mode::Apply, PauseKind::All, PauseKind::EVERYTHING, held).await,
        &format!("{label} pause all"),
    );
    assert_forbidden(
        pauses::pause(ops, permit, Mode::Apply, PauseKind::Unknown, "x", PauseRequest::new("")).await,
        &format!("{label} pause unknown"),
    );
    assert_forbidden(pauses::resume(ops, permit, PauseKind::Task, "inv_root").await, &format!("{label} resume task"));
    assert_forbidden(pauses::resume(ops, permit, PauseKind::Unknown, "x").await, &format!("{label} resume unknown"));
    assert_forbidden(
        overrides::add_override(
            ops,
            permit,
            Mode::Apply,
            OverrideRequest::new(vec!["inv_root".to_owned()], date(2030, 1, 8), ""),
        )
        .await,
        &format!("{label} add_override empty note"),
    );
    assert_forbidden(
        overrides::remove_override(ops, permit, targets.override_id).await,
        &format!("{label} remove_override"),
    );
}

#[tokio::test]
async fn unauthorized_callers_refused_with_zero_audit_rows_across_all_operations() {
    let db = TempDb::fresh().await;
    let ops = Operations::new(db.pool.clone(), test_registry());
    let operator = Permit::unrestricted(Actor::Client { name: "op".to_owned() });

    let (inv_chain, inv_queued) = seed_run(&db.pool, "invoicing_pipe", "inv_root", "inv_root", "queued").await;
    let (_, inv_failed) = seed_run(&db.pool, "invoicing_pipe", "inv_root", "inv_root", "failed").await;
    let backfill_id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('inv_root', '2030-01-01', '2030-01-02', '2030-01-01', 'seed') RETURNING backfill_id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let override_id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ('inv_root', '2030-01-07', 'seed', 'seed') RETURNING override_id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('task', 'inv_root', 'seed', 'h')")
        .execute(&db.pool)
        .await
        .unwrap();
    let targets = SeededTargets { inv_chain, inv_queued, inv_failed, backfill_id, override_id };

    let callers = [
        ("viewer", client("viewer", Access::viewer())),
        ("payments_scoped", client("pay", Access::viewer().allow_in(PAYMENTS, Actions::ALL))),
        ("payments_write_only", client("bot", Access::none().allow_in(PAYMENTS, Actions::ALL))),
    ];

    assert_eq!(db.audit_count().await, 0);
    for (label, permit) in &callers {
        assert_all_operations_forbidden(&ops, label, permit, &targets).await;
    }
    assert_eq!(db.audit_count().await, 0, "refused mutations must write zero audit rows");

    // Viewer gets Forbidden on overrides.add with empty schedules and empty note (check-before-validation).
    assert_forbidden(
        overrides::add_override(
            &ops,
            &callers[0].1,
            Mode::Apply,
            OverrideRequest::new(Vec::<String>::new(), date(2030, 1, 8), ""),
        )
        .await,
        "viewer overrides.add empty schedules",
    );

    // Sanity: operator still succeeds on start and writes one audit row.
    assert!(matches!(
        start::start(&ops, &operator, Mode::Apply, "inv_root", &StartRequest::default(), None).await,
        Ok(Acted::Done(Started::New(_)))
    ));
    assert_eq!(db.audit_count().await, 1);
}

#[tokio::test]
async fn no_oracle_for_write_only_on_unknown_targets() {
    let db = TempDb::fresh().await;
    let ops = Operations::new(db.pool.clone(), test_registry());

    let write_only = client("bot", Access::none().allow_in(PAYMENTS, Actions::ALL));
    let scoped_viewer = client("pay", Access::viewer().allow_in(PAYMENTS, Actions::ALL));
    let operator = Permit::unrestricted(Actor::Client { name: "bot".to_owned() });
    let bogus_uuid = Uuid::new_v4();
    let held = PauseRequest::new("n").until_resumed();

    // Write-only caller gets Forbidden (no oracle) on every unknown target.
    for (label, err) in [
        (
            "task",
            start::start(&ops, &write_only, Mode::Apply, "nope", &StartRequest::default(), None).await.unwrap_err(),
        ),
        (
            "schedule",
            start::start_schedule(&ops, &write_only, Mode::Apply, "nope", &StartRequest::default(), None)
                .await
                .unwrap_err(),
        ),
        ("run cancel", runs::cancel_run(&ops, &write_only, Mode::Apply, bogus_uuid).await.unwrap_err()),
        ("run retry", runs::retry(&ops, &write_only, Mode::Apply, bogus_uuid).await.unwrap_err()),
        (
            "run mark",
            runs::mark_succeeded(&ops, &write_only, Mode::Apply, bogus_uuid, MarkSucceededRequest::new(""))
                .await
                .unwrap_err(),
        ),
        ("run check_now", runs::check_now(&ops, &write_only, bogus_uuid).await.unwrap_err()),
        ("chain", chains::cancel_chain(&ops, &write_only, Mode::Apply, bogus_uuid).await.unwrap_err()),
        (
            "backfill start",
            backfills::start_backfill(
                &ops,
                &write_only,
                Mode::Apply,
                BackfillRequest::new("nope", date(2030, 1, 1), date(2030, 1, 2)),
            )
            .await
            .unwrap_err(),
        ),
        ("backfill cancel", backfills::cancel_backfill(&ops, &write_only, 99999).await.unwrap_err()),
        (
            "pause task",
            pauses::pause(&ops, &write_only, Mode::Apply, PauseKind::Task, "nope", held.clone()).await.unwrap_err(),
        ),
        (
            "pause schedule",
            pauses::pause(&ops, &write_only, Mode::Apply, PauseKind::Schedule, "nope", held).await.unwrap_err(),
        ),
        (
            "override add",
            overrides::add_override(
                &ops,
                &write_only,
                Mode::Apply,
                OverrideRequest::new(vec!["nope".to_owned()], date(2030, 1, 7), "n"),
            )
            .await
            .unwrap_err(),
        ),
        ("override remove", overrides::remove_override(&ops, &write_only, 99999).await.unwrap_err()),
    ] {
        let Error::Forbidden(msg) = err else { panic!("{label}: expected Forbidden, got {err:?}") };
        assert!(!msg.contains("payments") && !msg.contains("nope"), "{label}: leaked info in {msg}");
    }

    // Scoped viewer gets NotFound on unknown targets (since they already have global view).
    assert!(matches!(
        start::start(&ops, &scoped_viewer, Mode::Apply, "nope", &StartRequest::default(), None).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(runs::cancel_run(&ops, &scoped_viewer, Mode::Apply, bogus_uuid).await, Err(Error::NotFound(_))));
    assert!(matches!(
        chains::cancel_chain(&ops, &scoped_viewer, Mode::Apply, bogus_uuid).await,
        Err(Error::NotFound(_))
    ));
    // Operator with empty note on missing run preserves 0.9 BadRequest order.
    assert!(matches!(
        runs::mark_succeeded(&ops, &operator, Mode::Apply, bogus_uuid, MarkSucceededRequest::new("")).await,
        Err(Error::BadRequest(_))
    ));
}

#[tokio::test]
async fn idempotency_replay_checked_after_authorization() {
    let db = TempDb::fresh().await;
    let ops = Operations::new(db.pool.clone(), test_registry());

    let write_only = client("bot", Access::none().allow_in(PAYMENTS, Actions::ALL));
    let operator = Permit::unrestricted(Actor::Client { name: "bot".to_owned() });

    // Idempotency replay is refused BEFORE `repeated` returns `Started::Repeated`.
    let key = Some("idem-1".to_owned());
    let first = start::start(&ops, &operator, Mode::Apply, "inv_root", &StartRequest::default(), key.clone()).await;
    assert!(matches!(first, Ok(Acted::Done(Started::New(_)))), "{first:?}");
    assert_forbidden(
        start::start(&ops, &write_only, Mode::Apply, "inv_root", &StartRequest::default(), key.clone()).await,
        "idempotency replay after revocation",
    );
    assert!(matches!(
        start::start(&ops, &operator, Mode::Apply, "inv_root", &StartRequest::default(), key).await,
        Ok(Acted::Done(Started::Repeated(_)))
    ));
}

#[tokio::test]
async fn backfill_choices_chain_cancel_root_and_removed_targets() {
    let db = TempDb::fresh().await;
    let ops = Operations::new(db.pool.clone(), test_registry());

    let pay_only = client("pay-ops", Access::viewer().allow_in(PAYMENTS, Actions::ALL));
    let operator = Permit::unrestricted(Actor::Client { name: "op".to_owned() });

    // Backfill checks request.task, run_first, ignore_conditions_of — and ignores leave_out!
    let base = BackfillRequest::new("pay_root", date(2030, 1, 1), date(2030, 1, 2));
    let with_leave_out = BackfillRequest { leave_out: vec!["inv_after_pay".to_owned()], ..base.clone() };
    assert!(backfills::plan_backfill(&ops, &pay_only, &with_leave_out).await.is_ok());

    let with_run_first = BackfillRequest { run_first: vec!["inv_root".to_owned()], ..base.clone() };
    assert_forbidden(backfills::plan_backfill(&ops, &pay_only, &with_run_first).await, "run_first in other area");
    assert_forbidden(
        backfills::start_backfill(&ops, &pay_only, Mode::Apply, with_run_first).await,
        "start_backfill run_first in other area",
    );

    let with_ignore = BackfillRequest { ignore_conditions_of: vec!["inv_after_pay".to_owned()], ..base.clone() };
    assert_forbidden(
        backfills::plan_backfill(&ops, &pay_only, &with_ignore).await,
        "ignore_conditions_of in other area",
    );
    // Unknown extra task: Forbidden for scoped caller, BadRequest for operator.
    let with_unknown = BackfillRequest { run_first: vec!["no_such_task".to_owned()], ..base.clone() };
    assert_forbidden(backfills::plan_backfill(&ops, &pay_only, &with_unknown).await, "unknown run_first scoped");
    assert!(matches!(backfills::plan_backfill(&ops, &operator, &with_unknown).await, Err(Error::BadRequest(_))));

    // S11: chains.cancel checks `first_task` ONLY, even when a downstream task in another area is unfinished.
    let (pay_chain, _) = seed_run(&db.pool, "payments_pipe", "pay_root", "pay_root", "succeeded").await;
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, for_date)
         VALUES ($1, 'inv_after_pay', 'default', 0, now(), 'link', $2, 'null'::jsonb, md5($1::text),
                 'inv_after_pay@2030-01-01:' || md5($1::text), 'queued', 'waiting', '2030-01-01')",
    )
    .bind(Uuid::new_v4())
    .bind(pay_chain)
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(chains::cancel_chain(&ops, &pay_only, Mode::Apply, pay_chain).await.is_ok());

    // S11: backfills.cancel checks `backfill.task` ONLY, even if its current chain has downstream runs in another area.
    let bf_id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('pay_root', '2030-01-03', '2030-01-04', '2030-01-03', 'pay-ops') RETURNING backfill_id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(backfills::cancel_backfill(&ops, &pay_only, bf_id).await.is_ok());

    // Removed tasks and removed schedules require `everywhere` ONLY.
    let (gone_chain, gone_run) = seed_run(&db.pool, "old", "removed_task", "removed_task", "queued").await;
    assert_forbidden(runs::cancel_run(&ops, &pay_only, Mode::Apply, gone_run).await, "removed task cancel_run");
    assert_forbidden(chains::cancel_chain(&ops, &pay_only, Mode::Apply, gone_chain).await, "removed task cancel_chain");
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('schedule', 'gone_sched', 'op', 'h')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_forbidden(pauses::resume(&ops, &pay_only, PauseKind::Schedule, "gone_sched").await, "removed sched resume");
    assert!(pauses::resume(&ops, &operator, PauseKind::Schedule, "gone_sched").await.is_ok());

    let gone_override: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ('gone_sched', '2030-01-09', 'old', 'op') RETURNING override_id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_forbidden(overrides::remove_override(&ops, &pay_only, gone_override).await, "removed sched override");
    assert!(overrides::remove_override(&ops, &operator, gone_override).await.is_ok());
}

#[test]
fn permit_checks_queue_pause_grants_and_refusals() {
    const GHOST_QUEUE: Queue = Queue::named("ghost_q");
    let registry = test_registry();

    let q_viewer = client("q-ops", Access::viewer().allow_pause_queue(FAST));
    assert!(q_viewer.may_on_queue(Action::Pause, "fast") && q_viewer.may_on_queue(Action::Resume, "fast"));
    assert!(!q_viewer.may_on_queue(Action::Start, "fast") && !q_viewer.may_on_queue(Action::Pause, "default"));
    assert!(q_viewer.allowed_on_pause(&registry, Action::Pause, PauseKind::Queue, "fast").is_ok());
    assert!(q_viewer.allowed_on_pause(&registry, Action::Resume, PauseKind::Queue, "fast").is_ok());
    for (kind, name) in
        [(PauseKind::All, PauseKind::EVERYTHING), (PauseKind::Task, "pay_root"), (PauseKind::Schedule, "pay_root")]
    {
        assert_forbidden(q_viewer.allowed_on_pause(&registry, Action::Pause, kind, name), name);
    }

    let msg =
        assert_forbidden(q_viewer.allowed_on_pause(&registry, Action::Pause, PauseKind::Queue, "default"), "default");
    assert!(msg.contains("queue `default`") && msg.contains("only on `fast`") && !msg.contains("not used"), "{msg}");

    let ghost_viewer = client("ghost-q", Access::viewer().allow_pause_queue(GHOST_QUEUE));
    let ghost_msg =
        assert_forbidden(ghost_viewer.allowed_on_pause(&registry, Action::Pause, PauseKind::Queue, "fast"), "ghost");
    assert!(
        ghost_msg.contains("`ghost_q`") && ghost_msg.contains("not used by any task in this definition"),
        "{ghost_msg}"
    );

    let write_only = client("q-bot", Access::none().allow_pause_queue(FAST));
    for target in ["default", "no_such_queue"] {
        assert_eq!(
            assert_forbidden(write_only.allowed_on_queue(&registry, Action::Pause, target), target),
            "not allowed to perform `pause`"
        );
    }
}

#[tokio::test]
async fn queue_pause_and_resume_enforcement_no_oracle_and_audit() {
    let db = TempDb::fresh().await;
    let ops = Operations::new(db.pool.clone(), test_registry());
    let q_viewer = client("q-ops", Access::viewer().allow_pause_queue(FAST));
    let q_bot = client("q-bot", Access::none().allow_pause_queue(FAST));
    let held = PauseRequest::new("maintenance").until_resumed();

    assert!(pauses::pause(&ops, &q_viewer, Mode::Apply, PauseKind::Queue, "fast", held.clone()).await.is_ok());
    assert!(pauses::resume(&ops, &q_viewer, PauseKind::Queue, "fast").await.is_ok());
    assert_eq!(db.audit_count().await, 2);

    for (kind, name) in [
        (PauseKind::Queue, "default"),
        (PauseKind::All, PauseKind::EVERYTHING),
        (PauseKind::Task, "pay_root"),
        (PauseKind::Schedule, "pay_root"),
    ] {
        assert_forbidden(pauses::pause(&ops, &q_viewer, Mode::Apply, kind, name, held.clone()).await, name);
    }
    assert!(matches!(
        pauses::pause(&ops, &q_viewer, Mode::Apply, PauseKind::Queue, "no_such_queue", held.clone()).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(db.audit_count().await, 2);

    assert!(pauses::pause(&ops, &q_bot, Mode::Apply, PauseKind::Queue, "fast", held.clone()).await.is_ok());
    assert!(pauses::resume(&ops, &q_bot, PauseKind::Queue, "fast").await.is_ok());
    assert_eq!(db.audit_count().await, 4);

    for target in ["default", "no_such_queue"] {
        assert_eq!(
            assert_forbidden(
                pauses::pause(&ops, &q_bot, Mode::Apply, PauseKind::Queue, target, held.clone()).await,
                target
            ),
            "not allowed to perform `pause`"
        );
        assert_eq!(
            assert_forbidden(pauses::resume(&ops, &q_bot, PauseKind::Queue, target).await, target),
            "not allowed to perform `resume`"
        );
    }
    assert_eq!(db.audit_count().await, 4);
}
