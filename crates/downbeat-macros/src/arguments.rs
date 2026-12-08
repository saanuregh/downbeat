//! The arguments of `#[task(…)]` and `#[program(…)]`: only the task's `name`. Every other setting
//! is written on the task's pipeline entry, so one block says how, when and where it runs.

use proc_macro2::TokenStream;
use syn::punctuated::Punctuated;
use syn::{LitStr, Meta, Token};

/// What the attribute says.
#[derive(Default)]
pub(crate) struct Arguments {
    pub(crate) name: Option<LitStr>,
}

/// The settings the attribute once took, each now a method of the same name on the pipeline entry.
const ON_THE_PIPELINE_ENTRY: &[&str] = &[
    "accepts",
    "attempts",
    "backoff",
    "dates",
    "expect_success_every",
    "give_up_after",
    "if_changed",
    "keep_runs_at_most",
    "keep_runs_for",
    "kill_grace",
    "latest_date_only",
    "one_per",
    "priority",
    "queue",
    "recheck_every",
    "retry_on",
    "timeout",
];

pub(crate) fn parse(attribute: TokenStream) -> syn::Result<Arguments> {
    let metas = syn::parse::Parser::parse2(Punctuated::<Meta, Token![,]>::parse_terminated, attribute)?;
    let mut arguments = Arguments::default();
    for meta in metas {
        let key = meta.path().get_ident().map_or_default(ToString::to_string);
        let path = meta.path().clone();
        let refuse = |message: String| Err(syn::Error::new_spanned(&path, message));
        if key == "supports_dry_run" {
            return refuse("take `dry_run: DryRun` in the function instead".to_owned());
        }
        if ON_THE_PIPELINE_ENTRY.contains(&key.as_str()) {
            let arguments = if matches!(meta, Meta::Path(_)) { "" } else { "…" };
            return refuse(format!("`{key}` is set on the pipeline entry now: `pipeline.task(…).{key}({arguments})`"));
        }
        match meta {
            Meta::NameValue(pair) if key == "name" => {
                if arguments.name.is_some() {
                    return refuse("`name` is set twice".to_owned());
                }
                let value = pair.value;
                arguments.name = Some(syn::parse2(quote::quote!(#value))?);
            }
            _ => return refuse(format!("`{key}` is not a task option; a task takes only `name = \"…\"`")),
        }
    }
    Ok(arguments)
}
