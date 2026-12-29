use crate::types::RunStatus;
use serde_json::json;

use super::*;

#[test]
fn a_runs_query_is_written_as_the_params_it_is_read_from() {
    let query = RunsQuery::new().status(RunStatus::Failed).input("day", "2026-11-08").limit(7).cursor("u_1_x");
    let written = serde_json::to_value(Request::RunsList(query.clone())).unwrap();
    assert_eq!(
        written,
        json!({ "method": "runs.list", "params": {
            "status": "failed", "input": "day=2026-11-08", "limit": 7, "cursor": "u_1_x"
        } })
    );
    assert_eq!(serde_json::from_value::<Request>(written).unwrap(), Request::RunsList(query));

    let at = jiff::Timestamp::from_second(1_800_000_000).unwrap();
    let written = serde_json::to_value(Request::RunsList(RunsQuery::new().from(at))).unwrap();
    assert_eq!(written["params"], json!({ "from": "2027-01-15T08:00:00Z" }));
}

#[test]
fn every_list_writes_limit_and_cursor_among_its_params() {
    let page = PageRequest::new().limit(5).cursor("12");
    let lists = [
        (Request::PausesList { page: page.clone() }, json!({ "limit": 5, "cursor": "12" })),
        (
            Request::OverridesList { date: Some(jiff::civil::date(2030, 1, 7)), page: page.clone() },
            json!({ "date": "2030-01-07", "limit": 5, "cursor": "12" }),
        ),
        (
            Request::BackfillsList { task: Some("report".into()), page: page.clone() },
            json!({ "task": "report", "limit": 5, "cursor": "12" }),
        ),
        (Request::AuditList { page }, json!({ "limit": 5, "cursor": "12" })),
        (Request::AuditList { page: PageRequest::new() }, json!({})),
    ];
    for (request, params) in lists {
        let written = serde_json::to_value(&request).unwrap();
        assert_eq!(written["params"], params, "{}", request.method());
        assert_eq!(serde_json::from_value::<Request>(written).unwrap(), request);
    }
}

#[test]
fn a_list_refuses_a_param_it_does_not_take_and_reads_any_whole_limit() {
    let read = |params: serde_json::Value| {
        serde_json::from_value::<Request>(json!({ "method": "audit.list", "params": params }))
    };
    assert!(read(json!({ "before": 5 })).is_err());
    assert!(read(json!({ "limit": 1.5 })).is_err());
    assert_eq!(read(json!({ "limit": -3 })).unwrap(), Request::AuditList { page: PageRequest::new().limit(0) });
    assert_eq!(read(json!({ "limit": null })).unwrap(), Request::AuditList { page: PageRequest::new() });
    let huge = read(json!({ "limit": 10_000_000_000_i64 })).unwrap();
    assert_eq!(huge, Request::AuditList { page: PageRequest::new().limit(u32::MAX) });
}

#[test]
fn a_pause_of_a_kind_this_version_does_not_know_is_refused() {
    let read = |kind: &str| {
        serde_json::from_value::<Request>(
            json!({ "method": "pauses.remove", "params": { "kind": kind, "name": "w1" } }),
        )
    };
    assert!(read("queue").is_ok());
    for refused in ["worker", "unknown"] {
        let error = read(refused).expect_err(refused).to_string();
        assert!(error.contains("expected one of"), "{refused}: {error}");
    }
}

/// A method's call, and the JSON 0.3.1 writes for it.
fn call<M: Method>(method: M, json: &'static str) -> Vec<(Request, String, &'static str)> {
    let rpc = String::from_utf8(method.write_jsonrpc(7).unwrap()).unwrap();
    vec![(method.into(), rpc, json)]
}

/// A method's call and its preview, and the JSON 0.3.1 writes for each.
fn previewed<M: Previewable + Clone>(
    method: M,
    json: &'static str,
    preview: &'static str,
) -> Vec<(Request, String, &'static str)> {
    let rpc = String::from_utf8(method.write_jsonrpc(7).unwrap()).unwrap();
    let preview_rpc = String::from_utf8(method.write_preview_jsonrpc(7).unwrap()).unwrap();
    vec![(method.clone().into(), rpc, json), (method.into_preview(), preview_rpc, preview)]
}

#[test]
fn every_method_writes_the_wire_of_0_3_1() {
    use crate::methods::*;
    let id = Uuid::from_u128(1);
    let date = jiff::civil::date(2026, 12, 18);
    let at: Timestamp = "2026-12-18T09:30:00Z".parse().unwrap();
    let start = StartRequest::new(json!({ "day": "2026-12-18" })).priority(5);
    let mark = MarkSucceededRequest::new("fixed by hand").output(json!({ "rows": 3 }));
    let pause = PauseRequest::new("maintenance");
    let holiday = OverrideRequest::new(["nightly"], date, "holiday");
    let backfill = BackfillRequest::new("report", jiff::civil::date(2026, 12, 1), date);
    #[rustfmt::skip]
    let written = [
        call(TasksList {}, r#"{"method":"tasks.list","params":{}}"#),
        call(TasksGet { name: "report".into() }, r#"{"method":"tasks.get","params":{"name":"report"}}"#),
        previewed(
            TasksStart { name: "report".into(), request: start, idempotency_key: Some("k1".to_owned()) },
            r#"{"method":"tasks.start","params":{"name":"report","request":{"input":{"day":"2026-12-18"},"priority":5},"idempotency_key":"k1"}}"#,
            r#"{"method":"tasks.start","params":{"name":"report","request":{"input":{"day":"2026-12-18"},"priority":5},"idempotency_key":"k1","preview":true}}"#,
        ),
        call(PipelinesList {}, r#"{"method":"pipelines.list","params":{}}"#),
        call(PipelinesGet { name: "nightly".into() }, r#"{"method":"pipelines.get","params":{"name":"nightly"}}"#),
        call(ChainsGet { id }, r#"{"method":"chains.get","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
        previewed(
            ChainsCancel { id },
            r#"{"method":"chains.cancel","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
            r#"{"method":"chains.cancel","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
        ),
        call(RunsList(RunsQuery::new().task("report").limit(10)), r#"{"method":"runs.list","params":{"task":"report","limit":10}}"#),
        call(RunsGet { id }, r#"{"method":"runs.get","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
        previewed(
            RunsCancel { id },
            r#"{"method":"runs.cancel","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
            r#"{"method":"runs.cancel","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
        ),
        previewed(
            RunsRetry { id },
            r#"{"method":"runs.retry","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
            r#"{"method":"runs.retry","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
        ),
        previewed(
            RunsMarkSucceeded { id, request: mark },
            r#"{"method":"runs.mark_succeeded","params":{"id":"00000000-0000-0000-0000-000000000001","request":{"output":{"rows":3},"note":"fixed by hand"}}}"#,
            r#"{"method":"runs.mark_succeeded","params":{"id":"00000000-0000-0000-0000-000000000001","request":{"output":{"rows":3},"note":"fixed by hand"},"preview":true}}"#,
        ),
        call(RunsCheckNow { id }, r#"{"method":"runs.check_now","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
        call(CalendarSchedules { date: Some(date), page: PageRequest::new().limit(20) }, r#"{"method":"calendar.schedules","params":{"date":"2026-12-18","limit":20}}"#),
        call(
            CalendarOccurrences { date: None, schedule: Some("nightly".into()), from: Some(at), page: PageRequest::new().cursor("c") },
            r#"{"method":"calendar.occurrences","params":{"schedule":"nightly","from":"2026-12-18T09:30:00Z","cursor":"c"}}"#,
        ),
        call(SchedulesList { task: Some("report".into()) }, r#"{"method":"schedules.list","params":{"task":"report"}}"#),
        previewed(
            SchedulesRunNow { name: "nightly".into(), request: StartRequest::default(), idempotency_key: None },
            r#"{"method":"schedules.run_now","params":{"name":"nightly","request":{}}}"#,
            r#"{"method":"schedules.run_now","params":{"name":"nightly","request":{},"preview":true}}"#,
        ),
        call(QueuesList {}, r#"{"method":"queues.list","params":{}}"#),
        call(PausesList { page: PageRequest::new().limit(5) }, r#"{"method":"pauses.list","params":{"limit":5}}"#),
        previewed(
            PausesAdd { kind: PauseKind::Task, name: Some("report".into()), request: pause },
            r#"{"method":"pauses.add","params":{"kind":"task","name":"report","request":{"note":"maintenance"}}}"#,
            r#"{"method":"pauses.add","params":{"kind":"task","name":"report","request":{"note":"maintenance"},"preview":true}}"#,
        ),
        call(PausesRemove { kind: PauseKind::All, name: None }, r#"{"method":"pauses.remove","params":{"kind":"all"}}"#),
        call(OverridesList { date: Some(date), page: PageRequest::new() }, r#"{"method":"overrides.list","params":{"date":"2026-12-18"}}"#),
        previewed(
            OverridesAdd { request: holiday },
            r#"{"method":"overrides.add","params":{"request":{"schedules":["nightly"],"date":"2026-12-18","note":"holiday"}}}"#,
            r#"{"method":"overrides.add","params":{"request":{"schedules":["nightly"],"date":"2026-12-18","note":"holiday"},"preview":true}}"#,
        ),
        call(OverridesRemove { id: 7 }, r#"{"method":"overrides.remove","params":{"id":7}}"#),
        call(BackfillsList { task: None, page: PageRequest::new().cursor("12") }, r#"{"method":"backfills.list","params":{"cursor":"12"}}"#),
        call(BackfillsGet { id: 8 }, r#"{"method":"backfills.get","params":{"id":8}}"#),
        call(BackfillsDates { id: 8, not_done: true, page: PageRequest::new().limit(5) }, r#"{"method":"backfills.dates","params":{"id":8,"not_done":true,"limit":5}}"#),
        previewed(
            BackfillsStart { request: backfill },
            r#"{"method":"backfills.start","params":{"request":{"task":"report","from":"2026-12-01","to":"2026-12-18"}}}"#,
            r#"{"method":"backfills.start","params":{"request":{"task":"report","from":"2026-12-01","to":"2026-12-18"},"preview":true}}"#,
        ),
        call(BackfillsCancel { id: 8 }, r#"{"method":"backfills.cancel","params":{"id":8}}"#),
        call(AuditList { page: PageRequest::new() }, r#"{"method":"audit.list","params":{}}"#),
        call(ReportGet { days: Some(7) }, r#"{"method":"report.get","params":{"days":7}}"#),
    ]
    .concat();
    let previews = written.iter().filter(|(_, _, json)| json.contains(r#""preview":true"#)).count();
    assert_eq!(previews, 9);
    let mut methods = Vec::new();
    for (request, rpc, json) in written {
        assert_eq!(serde_json::to_string(&request).unwrap(), json, "{}", request.method());
        assert_eq!(serde_json::from_str::<Request>(json).unwrap(), request, "{json}");
        let expected_rpc = format!(r#"{{"jsonrpc":"2.0","id":7,{}"#, &json[1..]);
        assert_eq!(rpc, expected_rpc, "direct JSON-RPC for {}", request.method());
        let request_rpc = String::from_utf8(request.write_jsonrpc(7).unwrap()).unwrap();
        assert_eq!(request_rpc, expected_rpc, "Request JSON-RPC for {}", request.method());
        methods.push(request.method());
    }
    methods.sort_unstable();
    methods.dedup();
    let mut listed = Request::METHODS.to_vec();
    listed.sort_unstable();
    assert_eq!(methods, listed);
}
