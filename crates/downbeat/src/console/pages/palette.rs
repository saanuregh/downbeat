//! What the search (`keys.js`) says of each task: beside its name how it stands, and of the one selected why, how it
//! did on the last 14 days, how long it usually takes and when it runs next. The names are on every page already, so
//! the search works before this is read, and without it.

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use maud::html;

use super::charts;
use super::task::task_path;
use super::tasks::TasksNow;
use super::tasks::stands::{Says, Stands};
use crate::console::components::badge;
use crate::console::{Console, Page, PageCtx, PageResult, Section};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/search", get(search))
}

async fn search(ctx: PageCtx) -> PageResult {
    // Opened by its address there is no search to fill, and the list of tasks says the same.
    if !ctx.partial {
        return Ok(Page::see_other(Section::Tasks.path()));
    }
    let page = ctx.section(Section::Tasks);
    let now = TasksNow::read(&page, page.ops().registry().tasks.values().collect()).await?;
    let says = Says::new(&page, &now);
    page.ok(html! {
        div data-test="states" {
            @for task in now.rows() {
                @let Stands { tone, word, rest, why, facts } = says.stands(&task);
                div data-state-of=(task_path(task.task.spec.name)) data-test="state-of" {
                    span.palette-state { (badge(tone, word)) " " (rest) }
                    div.said { b { (why) } span { (facts.join(" · ")) } }
                    (charts::plain_strip(task.task.spec.name, &task.days))
                }
            }
        }
    })
}
