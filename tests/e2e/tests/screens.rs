//! Every screen of the console renders against a real scheduler, in a real browser: each route
//! shows its heading and its data, and none shows an error (an element with the alert role). Runs when a Chromium-based browser is
//! found (`DOWNBEAT_TEST_BROWSER`, or `chromium`, `chromium-browser` or `google-chrome` on `PATH`);
//! otherwise it reports itself skipped.

use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use downbeat_e2e::*;
use support::{Database, SOON, finished, finished_job, with_api_at};

fn browser() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("DOWNBEAT_TEST_BROWSER") {
        return Some(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH")?;
    ["chromium", "chromium-browser", "google-chrome"]
        .iter()
        .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// The page as the browser builds it, once the screens have fetched their data.
async fn rendered(browser: &Path, url: String) -> String {
    let browser = browser.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let output = Command::new(browser)
            .args(["--headless=new", "--no-sandbox", "--disable-gpu", "--virtual-time-budget=8000", "--dump-dom"])
            .arg(&url)
            .stderr(Stdio::null())
            .output()
            .expect("the browser runs");
        String::from_utf8_lossy(&output.stdout).into_owned()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn every_screen_renders_its_data_without_an_error() {
    let Some(browser) = browser() else {
        eprintln!("skipped: no Chromium-based browser found; set DOWNBEAT_TEST_BROWSER");
        return;
    };
    let database = Database::fresh().await;
    let (_app, client, scheduler) = with_api_at(&database).await;
    let console = support::local_console(&scheduler).await;
    let base = &console.base;

    // Something to show: a chain of echo and its children.
    let started = client.start("echo", &Text { text: "on screen".into() }).send().await.unwrap();
    let run = finished(&database.pool, started.run_id(), SOON).await;
    finished_job(&database.pool, "both", SOON).await;
    let warned = client.start("warns", &Text { text: "row 7".into() }).send().await.unwrap();
    let warned = finished(&database.pool, warned.run_id(), SOON).await;

    let screens: [(String, &[&str]); 15] = [
        ("/s/local".into(), &["Overview", "Failing", "Paused"]),
        (
            "/s/local/report".into(),
            &[
                "Report",
                "Failed yesterday",
                "No failed run from yesterday is in the history.",
                "echo",
                "Today",
                "Warned yesterday",
                "1 warned",
            ],
        ),
        ("/s/local/calendar".into(), &["Calendar", "Timeline"]),
        ("/s/local/pipelines".into(), &["Pipelines", "basics", "latest chain began"]),
        ("/s/local/pipelines/basics".into(), &["Jobs and links", "Recent chains", "shout"]),
        ("/s/local/jobs".into(), &["Jobs", "echo", "Succeeded."]),
        ("/s/local/jobs/echo".into(), &["What starts it", "Recent runs", "Input"]),
        ("/s/local/runs".into(), &["Runs", "Succeeded.", "echo", "1 warning"]),
        // A time window in the URL fills the From and To fields and filters the list.
        ("/s/local/runs?from=2000-01-01T00:00:00Z&to=2100-01-01T00:00:00Z".into(), &["Runs", "From (", "Succeeded."]),
        (format!("/s/local/runs/{}", run.run_id), &["echo", "Input", "Output", "on screen"]),
        (
            format!("/s/local/runs/{}", warned.run_id),
            &["Succeeded with a warning: row 7 skipped.", "Warnings", "1 warning"],
        ),
        (format!("/s/local/chains/{}", run.chain_id), &["Job by job", "shout", "both"]),
        // The test product has a queue no worker serves; the screen says so, as a warning.
        ("/s/local/queues".into(), &["Queues", "default", "No running worker serves this queue."]),
        ("/s/local/audit".into(), &["Audit", "start"]),
        ("/access".into(), &["Access", "This machine", "administer", "runs with --local"]),
    ];
    for (path, expected) in screens {
        let page = rendered(&browser, format!("{base}{path}")).await;
        assert!(!page.contains("screens were not built"), "the console was built without its screens");
        assert!(!page.contains(ERROR), "{path} shows an error: {}", error_text(&page));
        for text in expected {
            assert!(page.contains(text), "{path} does not show {text:?}");
        }
    }
}

/// How the screens mark an error, as opposed to a warning: an element with the alert role.
const ERROR: &str = "role=\"alert\"";

/// The text after the first error on a page, for the failure message.
fn error_text(page: &str) -> &str {
    page.split(ERROR).nth(1).and_then(|rest| rest.split("</").next()).unwrap_or("")
}
