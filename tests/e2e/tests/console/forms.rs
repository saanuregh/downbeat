//! The console's forms as a person fills them in: Back from a preview keeps what was typed, and a
//! field's error is tied to the field, for a screen reader to say with it.

use crate::support::fresh_local_console;

#[tokio::test]
async fn back_from_a_preview_shows_the_form_as_it_was_filled_in() {
    let (_database, _app, console) = fresh_local_console().await;

    let typed = [("input.text", "typed by hand"), ("without_children", "true"), ("start_key", "k1")];
    let preview = console.preview("/tasks/echo/start", &typed).await;
    // A server of an older version does not know Back's field, and must not take it for a confirm.
    assert!(preview.attribute("input[name=confirm]", "value").is_none(), "only the Confirm button confirms");
    let form = console.back(&preview).await;
    assert_eq!(form.status, 200, "{}", form.html.html());
    assert!(form.text("refused").is_none(), "nothing was refused");
    assert_eq!(form.attribute("#input-text", "value").as_deref(), Some("typed by hand"));
    assert!(form.attribute("#without-children", "checked").is_some());
    assert_eq!(form.attribute("[name=start_key]", "value").as_deref(), Some("k1"), "still the one start");

    let typed = [("from", "2030-01-07"), ("to", "2030-01-08"), ("continue_on_failure", "true")];
    let form = console.back(&console.preview("/tasks/dated/backfill", &typed).await).await;
    assert_eq!(form.attribute("#from", "value").as_deref(), Some("2030-01-07"));
    assert!(form.attribute("#continue-on-failure", "checked").is_some());

    let typed = [("note", "disk work"), ("until", "2099-01-02T03:04")];
    let form = console.back(&console.preview("/pauses/queue/default", &typed).await).await;
    assert_eq!(form.attribute("#note", "value").as_deref(), Some("disk work"));
    assert_eq!(form.attribute("#until", "value").as_deref(), Some("2099-01-02T03:04"));

    let typed = [("date", "2030-01-07"), ("schedule", "report"), ("note", "holiday")];
    let form = console.back(&console.preview("/calendar/overrides", &typed).await).await;
    assert_eq!(form.attribute("#override-note", "value").as_deref(), Some("holiday"));
    assert!(form.attribute("[name=schedule][value=report]", "checked").is_some());
    let day = form.attribute("[data-test=back]", "href");
    assert_eq!(day.as_deref(), Some("/calendar?date=2030-01-07"), "and Back again leaves the form");
}

#[tokio::test]
async fn a_fields_error_describes_its_field() {
    let (_database, _app, console) = fresh_local_console().await;
    let backfill = console.preview("/tasks/dated/backfill", &[("from", "2030-01-07")]).await;
    let start = console.preview("/tasks/dated/start", &[("for_date", "soon")]).await;
    let input = console.preview("/tasks/reads_a_market/start", &[("input.holidays_of", "nse")]).await;
    for (page, field) in [(backfill, "#to"), (start, "#for-date"), (input, "#input-market")] {
        let error =
            page.attribute(field, "aria-describedby").unwrap_or_else(|| panic!("{field}:\n{}", page.html.html()));
        assert_eq!(page.attribute(&format!("#{error}"), "data-test").as_deref(), Some("field-error"), "{field}");
    }
}
