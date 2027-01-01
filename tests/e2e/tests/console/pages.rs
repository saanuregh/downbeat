//! The console the server serves in `DOWNBEAT_LOCAL` mode, read as a person reads it: every screen
//! renders in the frame, an unknown address gets the not-found page, every answer carries a strict
//! content policy, a form without the session's CSRF token is refused, and only this machine's
//! own names are answered.

use crate::support;

use super::calendar::texts;
use scraper::Selector;
use support::rpc::local_rpc_without_worker;
use support::{Console, Database, fresh_local_console, local_console, seed_queued};

#[tokio::test]
async fn every_screen_renders_in_the_frame_with_its_section_marked() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let (run, chain): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE finished_at IS NULL")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let (_app, console) = local_console(&database).await;

    let screens = [
        ("/".to_owned(), "Overview", "Overview"),
        ("/tasks".to_owned(), "Tasks", "Tasks"),
        ("/tasks/echo".to_owned(), "Tasks", "echo"),
        ("/tasks/echo/start".to_owned(), "Tasks", "Start echo"),
        ("/tasks/dated/backfill".to_owned(), "Tasks", "Backfill dated"),
        ("/pauses/task/echo".to_owned(), "Tasks", "Pause task echo"),
        ("/runs".to_owned(), "Runs", "Runs"),
        (format!("/runs/{run}"), "Runs", "Run "),
        (format!("/chains/{chain}"), "Runs", "Chain "),
        ("/pipelines".to_owned(), "Pipelines", "Pipelines"),
        ("/pipelines/basics".to_owned(), "Pipelines", "basics"),
        ("/queues".to_owned(), "Queues", "Queues"),
        ("/calendar".to_owned(), "Calendar", "Calendar"),
        ("/audit".to_owned(), "Audit", "Audit"),
    ];
    for (path, section, title) in screens {
        let page = console.page(&path).await;
        // One header a page. The tab is named as its page is, so tabs on two tasks tell apart, but for a run,
        // whose tab names its task too, the overview, whose title is an answer, and the calendar, whose title is
        // the day.
        let title_shown = page.title();
        let tab = title_shown.strip_suffix(" · downbeat").expect("the product's name");
        assert_eq!(texts(&page, "main h1").len(), 1, "{path}");
        let heading = page.text("heading").unwrap();
        assert_eq!(texts(&page, "header.head > h1"), [heading.as_str()], "{path}");
        match title {
            "Run " => assert!(tab.starts_with("echo · run ") && heading.starts_with(title), "{tab}, {heading}"),
            "Overview" | "Calendar" => assert_eq!(tab, title),
            _ => assert!(heading.starts_with(title) && heading == tab, "{path}: {heading}, {tab}"),
        }
        assert_eq!(page.text("zone").as_deref(), Some("Times in UTC"), "{path} names the zone of its times");
        assert!(!texts(&page, "main").concat().contains("times in UTC"), "{path} says it once");
        assert_eq!(texts(&page, "header.head > .actions").len(), texts(&page, "main .head .actions").len(), "{path}");
        assert!(page.attribute("a.brand > svg.mark", "viewBox").is_some(), "{path} shows the logo");
        assert_eq!(page.attribute("nav a.current", "href").as_deref(), Some(section_path(section)), "{path}");
        assert_eq!(page.text("person").unwrap(), "local@localhost · local mode", "{path}");
        assert_eq!(page.headers["cache-control"], "no-store", "{path}");
    }
}

fn section_path(section: &str) -> &'static str {
    match section {
        "Overview" => "/",
        "Tasks" => "/tasks",
        "Runs" => "/runs",
        "Pipelines" => "/pipelines",
        "Queues" => "/queues",
        "Calendar" => "/calendar",
        "Audit" => "/audit",
        other => panic!("no section {other}"),
    }
}

/// Where a page's state or its actions change, a refresh brings its header too.
#[tokio::test]
async fn a_refresh_brings_a_changed_state_with_its_actions() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let (run, chain): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let live = |path: &str| {
        let (console, path) = (&console, path.to_owned());
        async move {
            let answer = console.refresh(&path).await.text().await.unwrap();
            let page = scraper::Html::parse_fragment(&answer);
            let of = |selector: &str| {
                let header = Selector::parse(&format!("section[data-live-url] header.head {selector}")).unwrap();
                page.select(&header).flat_map(|each| each.text().collect::<Vec<_>>()).collect::<Vec<_>>().join(" ")
            };
            (of(".state-lines"), of(".actions"))
        }
    };
    let paths = [format!("/runs/{run}"), format!("/chains/{chain}"), "/tasks/echo".to_owned(), "/queues".to_owned()];
    for path in &paths {
        assert!(!live(path).await.1.is_empty(), "{path} can be acted on");
    }
    console.act("/pauses/task/echo", &[("note", "disk work"), ("until_resumed", "true")]).await;
    let (state, actions) = live("/tasks/echo").await;
    assert!(state.contains("paused") && state.contains("disk work") && actions.contains("Resume"), "{state} {actions}");
    console.act("/pauses/all/all", &[("note", "everything stops"), ("until_resumed", "true")]).await;
    for path in ["/", "/queues", "/tasks/echo"] {
        assert!(live(path).await.0.contains("everything stops"), "{path}");
    }
    console.act(&format!("/chains/{chain}/cancel"), &[]).await;
    for path in &paths[..2] {
        let (state, actions) = live(path).await;
        assert!(state.contains("cancelled") && !actions.contains("Cancel"), "{path}: {state} {actions}");
    }
}

#[tokio::test]
async fn the_sidebar_groups_its_sections_and_shows_the_browsers_choice_of_refresh() {
    let (_database, _app, console) = fresh_local_console().await;
    let page = console.page("/").await;
    let sidebar = Selector::parse("[data-test=sections] :is(a, .group-name)").unwrap();
    let shown: Vec<String> = page.html.select(&sidebar).map(|each| each.text().collect()).collect();
    let groups = "Overview, Activity, Calendar, Queues, Runs, Definitions, Pipelines, Tasks, Records, Audit";
    assert_eq!(shown.join(", "), groups);
    let menu = page.attribute("button.menu", "popovertarget").expect("a phone has them behind a button");
    for part in ["sections", "auto-refresh", "person"] {
        assert!(page.attribute(&format!("#{menu}[popover] [data-test={part}]"), "data-test").is_some(), "{part}");
    }

    let choices = Selector::parse("[data-test=auto-refresh] option").unwrap();
    let choices: Vec<String> = page.html.select(&choices).map(|each| each.text().collect()).collect();
    assert_eq!(choices, ["off", "10 sec", "1 min", "5 min", "10 min"]);
    let chosen = "[data-test=auto-refresh] option[selected]";
    assert_eq!(page.attribute(chosen, "value").as_deref(), Some("0"), "off until someone chooses");
    for (cookie, shown) in [("300", "300"), ("7", "0"), ("soon", "0")] {
        let page = Console::with_cookie(&console.base, &format!("downbeat_refresh={cookie}")).page("/runs").await;
        assert_eq!(page.attribute(chosen, "value").as_deref(), Some(shown), "{cookie}");
    }
}

#[tokio::test]
async fn an_unknown_address_gets_the_not_found_page_in_the_frame() {
    let (_database, _app, console) = fresh_local_console().await;
    for path in ["/nowhere", "/tasks/echo/nowhere/deeper", "/runs/not-a-run-id", "/api/me"] {
        let page = console.get(path).await;
        assert_eq!(page.status, 404, "{path}");
        assert_eq!(page.text("heading").as_deref(), Some("Page not found"), "{path}");
        assert_eq!(page.title(), "Page not found · downbeat", "{path}");
        assert!(page.text("person").is_some(), "{path} is shown in the frame");
    }
}

#[tokio::test]
async fn an_action_opened_by_its_address_gets_a_page_in_the_frame() {
    let (_database, _app, console) = fresh_local_console().await;
    let run = uuid::Uuid::nil();
    for path in [
        format!("/runs/{run}/cancel"),
        format!("/runs/{run}/check-now"),
        format!("/runs/{run}/retry"),
        format!("/runs/{run}/restart"),
        format!("/chains/{run}/cancel"),
        format!("/calendar/runs/{run}/retry"),
        "/calendar/overrides".to_owned(),
        "/calendar/overrides/1/remove".to_owned(),
        "/pauses/task/echo/resume".to_owned(),
        "/tasks/dated/backfills/1/cancel".to_owned(),
        "/tasks/echo/schedules/any/run-now".to_owned(),
    ] {
        let page = console.get(&path).await;
        assert_eq!((page.status, page.headers["allow"].to_str().unwrap()), (405, "POST"), "{path}");
        assert_eq!(page.text("heading").as_deref(), Some("Nothing to open here"), "{path}");
        assert!(page.text("person").is_some(), "{path} is shown in the frame");
    }
}

#[tokio::test]
async fn a_page_answering_a_form_may_be_kept_to_go_back_to() {
    let (_database, _app, console) = fresh_local_console().await;
    let start = "/tasks/echo/start";
    let preview = console.preview(start, &[("date_choice", "latest")]).await;
    let form_again = console.back(&preview).await;
    let refused = console.preview(start, &[("date_choice", "another")]).await;
    let not_found = console.preview("/nowhere", &[]).await;
    let answers = [
        ("preview", 200, preview),
        ("Back", 200, form_again),
        ("refused", 422, refused),
        ("not found", 404, not_found),
    ];
    for (what, status, page) in answers {
        assert_eq!(
            (page.status, &page.headers["cache-control"]),
            (status, &"private, no-cache".parse().unwrap()),
            "{what}"
        );
    }
    assert_eq!(console.page(start).await.headers["cache-control"], "no-store", "the form opened by its address");
}

#[tokio::test]
async fn every_answer_carries_a_strict_content_policy() {
    let (_database, _app, console) = fresh_local_console().await;
    for path in ["/", "/runs", "/nowhere", "/assets/style.css", "/assets/favicon.svg", "/favicon.ico", "/auth/sign-in"]
    {
        let answer = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(format!("{}{path}", console.base))
            .send()
            .await
            .unwrap();
        let headers = answer.headers();
        assert_eq!(
            headers["content-security-policy"],
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; form-action 'self'; \
             frame-ancestors 'none'; base-uri 'none'",
            "{path}"
        );
        assert_eq!(headers["x-content-type-options"], "nosniff", "{path}");
        assert_eq!(headers["referrer-policy"], "same-origin", "{path}");
    }
    let page = console.page("/").await;
    let script = page.attribute("script", "src").unwrap();
    assert!(script.starts_with("/assets/live.js?v="), "{script}");
    let live_js = reqwest::get(format!("{}{script}", console.base)).await.unwrap();
    assert_eq!(live_js.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert!(live_js.text().await.unwrap().contains("X-Downbeat-Partial"), "the console live-refresh script");
    let keys = page.attribute("script[src^=\"/assets/keys.js?v=\"]", "src").unwrap();
    let keys_js = reqwest::get(format!("{}{keys}", console.base)).await.unwrap();
    assert_eq!(keys_js.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert!(keys_js.text().await.unwrap().contains("palette-items"), "the console keyboard script");
    // In a rolling deploy an old server may be asked for a new page's script; were its answer kept,
    // the browser would run the old script under the new address for a year.
    for address in ["/assets/live.js?v=0123456789abcdef", "/assets/live.js"] {
        let other = reqwest::get(format!("{}{address}", console.base)).await.unwrap();
        assert_eq!((other.status().as_u16(), &other.headers()["cache-control"]), (200, &"no-store".parse().unwrap()));
    }
    // Read as text: the parsed page keeps a template's content out of its tree.
    let frame = reqwest::get(format!("{}/", console.base)).await.unwrap().text().await.unwrap();
    assert!(
        frame.contains(r#"<a href="/tasks/echo" data-kind="Task">echo</a>"#),
        "the frame lists the definition's tasks for the command palette"
    );
}

#[tokio::test]
async fn a_form_without_the_sessions_csrf_token_is_refused() {
    let (_database, _app, console) = fresh_local_console().await;

    let without = console.post("/nowhere", &[("task", "echo")]).await;
    assert_eq!(without.status(), 403, "a post without the token");
    let wrong = console.post("/nowhere", &[("task", "echo"), ("csrf", "not-the-token")]).await;
    assert_eq!(wrong.status(), 403, "a post with another token");
    let csrf = console.csrf().await;
    let with = console.post("/nowhere", &[("task", "echo"), ("csrf", &csrf)]).await;
    assert_eq!(with.status(), 404, "the token gets the post through, to the not-found page");
}

#[tokio::test]
async fn in_local_mode_only_this_machines_own_names_on_its_port_are_answered() {
    let (_database, _app, console) = fresh_local_console().await;
    let port = console.base.rsplit_once(':').unwrap().1.parse::<u16>().unwrap();
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let status = |path: &'static str, host: String| {
        let (http, base) = (http.clone(), console.base.clone());
        async move {
            let response = http.get(format!("{base}{path}")).header("host", &host).send().await.unwrap();
            (host, response.status().as_u16())
        }
    };

    for host in [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")] {
        assert_eq!(status("/", host.clone()).await, (host, 200));
    }
    let other = port.wrapping_add(1);
    for host in [
        "attacker.example".to_owned(),
        "localhost".to_owned(),
        "[::1]".to_owned(),
        "127.0.0.1".to_owned(),
        format!("localhost:{other}"),
        format!("[::1]:{other}"),
        format!("127.0.0.1:{other}"),
        format!("localhost:{port}0"),
    ] {
        for path in ["/", "/auth/sign-in", "/nowhere", "/assets/style.css"] {
            assert_eq!(status(path, host.clone()).await, (host.clone(), 403), "{path}");
        }
    }
    let rpc = http
        .post(format!("{}/rpc", console.base))
        .header("host", "attacker.example")
        .header("authorization", format!("Bearer {}", downbeat::rpc::LOCAL_DEVELOPMENT_KEY))
        .body("{}")
        .send()
        .await;
    assert_eq!(rpc.unwrap().status(), 403, "the local RPC key is guarded against DNS rebinding too");
    let here = format!("127.0.0.1:{port}");
    for (header, value) in [
        ("forwarded", "for=192.0.2.60;proto=https"),
        ("x-forwarded-for", "192.0.2.60"),
        ("x-forwarded-host", "attacker.example"),
        ("via", "1.1 proxy.example"),
    ] {
        let proxied = http.get(format!("{}/", console.base)).header("host", &here).header(header, value).send().await;
        assert_eq!(proxied.unwrap().status(), 403, "a request through a proxy, with {header}");
    }
    let health = http.get(format!("{}/healthz", console.base)).header("host", "attacker.example").send().await;
    assert_eq!(health.unwrap().status(), 200, "the health checks are not the console's");
}

#[tokio::test]
async fn without_console_or_local_the_server_serves_no_pages() {
    let database = Database::fresh().await;
    let (_, hash) = support::rpc::new_key();
    let (_app, base) = support::with_api_keys(&database, &format!("product={hash}")).await;
    let console = Console::new(&base);
    let page = console.get("/").await;
    assert_eq!(page.status, 404);
    assert!(page.headers.get("content-security-policy").is_none(), "no console answered");
}
