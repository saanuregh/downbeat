//! The macros of downbeat: `#[task]`, `#[program]` and `#[derive(TaskData)]`.
//!
//! Each turns what a product writes into the handle and trait implementations the engine uses.
//! The generated code refers to the `downbeat` crate by its absolute path.

mod data;
mod doc;
mod limits;
mod program;
mod task;

use proc_macro::TokenStream;

/// Turns an async function into a task: a handle of the same name that pipelines refer to.
///
/// ```ignore
/// const HEAVY: Queue = Queue::named("heavy");
///
/// #[task(queue = HEAVY, timeout = 2.hours(), attempts = 3)]
/// async fn build_candles(run: Run, prices: Prices, state: &AppState) -> TaskResult<Candles> { todo!() }
/// ```
#[proc_macro_attribute]
pub fn task(attribute: TokenStream, item: TokenStream) -> TokenStream {
    task::expand(attribute.into(), item.into(), task::Kind::Function)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Turns a function that returns a `downbeat::Program` into a task done by that program.
///
/// ```ignore
/// #[program(queue = HEAVY)]
/// fn export_csv(input: Candles) -> Program { Program::new("./export").arg(input.day) }
/// ```
#[proc_macro_attribute]
pub fn program(attribute: TokenStream, item: TokenStream) -> TokenStream {
    task::expand(attribute.into(), item.into(), task::Kind::Program)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Implements `TaskData` for a struct or enum that also derives `Serialize` and `Deserialize`.
/// Mark a field that should not count when comparing inputs with `#[task_data(not_compared)]`.
#[proc_macro_derive(TaskData, attributes(task_data))]
pub fn derive_task_data(item: TokenStream) -> TokenStream {
    data::expand(item.into()).unwrap_or_else(syn::Error::into_compile_error).into()
}
