//! The macros of downbeat: `#[task]` and `#[derive(TaskData)]`.
//!
//! Each turns what a product writes into the handle and trait implementations the engine uses.
//! The generated code refers to the `downbeat` crate by its absolute path.

mod arguments;
mod data;
mod data_field_kind;
mod data_identity;
mod doc;
mod serde_attrs;
mod task;

use proc_macro::TokenStream;

/// Turns an async function into a task: a handle of the same name that pipelines refer to. The
/// attribute takes only an optional `name = "…"`; the task's settings go on its pipeline entry.
///
/// The task's name is the function's name, without the `r#` of a raw identifier, unless
/// `name = "…"` gives another; it has only ASCII letters, digits, `_` and `-`. The database stores
/// it with every run and pause, and a schedule's name starts with it, overrides included,
/// so renaming the function renames the task: its pauses and overrides stop applying, runs queued
/// under the old name are never started, and its history no longer counts for its conditions. To
/// rename the function and keep the task, pin the old name with `#[task(name = "old_name")]`.
///
/// ```ignore
/// #[task]
/// async fn build_candles(run: Run, prices: Prices, state: &AppState) -> TaskResult<Candles> { todo!() }
///
/// fn candles(pipeline: &mut Pipeline<AppState>) {
///     pipeline.task(build_candles).queue(HEAVY).timeout(2.hours()).retries(2);
/// }
/// ```
#[proc_macro_attribute]
pub fn task(attribute: TokenStream, item: TokenStream) -> TokenStream {
    task::expand(attribute.into(), item.into()).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Implements `TaskData` for a struct or enum that also derives `Serialize` and `Deserialize`.
/// Mark a field that should not count when comparing inputs with `#[task_data(not_compared)]`.
#[proc_macro_derive(TaskData, attributes(task_data))]
pub fn derive_task_data(item: TokenStream) -> TokenStream {
    data::expand(item.into()).unwrap_or_else(syn::Error::into_compile_error).into()
}
