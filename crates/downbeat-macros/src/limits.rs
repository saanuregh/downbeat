//! The arguments of `#[task(…)]` and `#[program(…)]`: limits, the task's name and its dates.

use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, LitStr, Meta, Token};

/// What the attribute says.
#[derive(Default)]
pub(crate) struct Arguments {
    pub(crate) name: Option<LitStr>,
    /// For `one_per = field`: the field.
    pub(crate) one_per: Option<Ident>,
    /// Statements that set the limits on `limits`.
    pub(crate) settings: Vec<TokenStream>,
    /// `latest_date_only`, with where it was written, for an error on an undated function.
    pub(crate) latest_date_only: Option<syn::Path>,
    /// `dates = rule`: the function that says which dates the task has.
    pub(crate) dates: Option<Expr>,
    /// `not_before = rule`: the function that says when a date's run may start.
    pub(crate) not_before: Option<Expr>,
    /// `not_after = rule`: the function that says by when a date's runs must start.
    pub(crate) not_after: Option<Expr>,
    /// `environments = ["production"]`, or a constant list: the only environments the task exists in.
    pub(crate) environments: Option<Expr>,
    /// `if_changed`: skip a run whose input is the one the task last succeeded on. Kept with where
    /// it was written, for an error on a function with no input.
    pub(crate) if_changed: Option<syn::Path>,
}

const FLAGS: &[&str] = &["if_changed", "latest_date_only", "supports_dry_run"];
const VALUES: &[&str] = &[
    "dates",
    "not_before",
    "not_after",
    "environments",
    "name",
    "queue",
    "priority",
    "timeout",
    "kill_grace",
    "attempts",
    "backoff",
    "retry_on",
    "recheck_every",
    "give_up_after",
    "one_per",
    "keep_runs_for",
    "keep_runs_at_most",
    "expect_success_every",
];

pub(crate) fn parse(attribute: TokenStream) -> syn::Result<Arguments> {
    let metas = syn::parse::Parser::parse2(Punctuated::<Meta, Token![,]>::parse_terminated, attribute)?;
    let mut arguments = Arguments::default();
    let mut seen = Vec::new();
    for meta in metas {
        let key = meta.path().get_ident().map_or_default(ToString::to_string);
        if seen.contains(&key) {
            return Err(syn::Error::new_spanned(meta.path(), format!("`{key}` is set twice")));
        }
        seen.push(key.clone());
        match meta {
            Meta::Path(path) => {
                let setting = match key.as_str() {
                    "latest_date_only" => {
                        arguments.latest_date_only = Some(path);
                        continue;
                    }
                    "if_changed" => {
                        arguments.if_changed = Some(path);
                        continue;
                    }
                    "supports_dry_run" => quote!(limits.supports_dry_run = true;),
                    _ => return Err(unknown(&path, &key)),
                };
                arguments.settings.push(setting);
            }
            Meta::NameValue(pair) => {
                let value = pair.value;
                let setting = match key.as_str() {
                    "name" => {
                        arguments.name = Some(syn::parse2(quote!(#value))?);
                        continue;
                    }
                    "dates" => {
                        arguments.dates = Some(value);
                        continue;
                    }
                    "not_before" => {
                        arguments.not_before = Some(value);
                        continue;
                    }
                    "not_after" => {
                        arguments.not_after = Some(value);
                        continue;
                    }
                    "environments" => {
                        arguments.environments = Some(environments(value)?);
                        continue;
                    }
                    "one_per" => {
                        let field: Ident = syn::parse2(quote!(#value)).map_err(|_| {
                            syn::Error::new_spanned(&value, "one_per names a field of the input: `one_per = broker_id`")
                        })?;
                        let text = field.to_string();
                        arguments.one_per = Some(field);
                        quote!(limits.turn = ::downbeat::__private::Turn::OnePer(::downbeat::__private::one_per_field(#text));)
                    }
                    "queue" => quote!(limits.queue = #value;),
                    "priority" => quote!(limits.priority = #value;),
                    "timeout" => quote!(limits.timeout = #value;),
                    "kill_grace" => quote!(limits.kill_grace = ::core::option::Option::Some(#value);),
                    "attempts" => quote!(limits.attempts = #value;),
                    "backoff" => quote!(limits.backoff = ::downbeat::__private::Backoff::from(#value);),
                    "retry_on" => retry_on(&value)?,
                    "recheck_every" => quote!(limits.recheck_every = #value;),
                    "give_up_after" => quote!(limits.give_up_after = #value;),
                    "keep_runs_for" => quote!(limits.keep_runs_for = #value;),
                    "keep_runs_at_most" => quote!(limits.keep_runs_at_most = ::core::option::Option::Some(#value);),
                    "expect_success_every" => {
                        quote!(limits.expect_success_every = ::core::option::Option::Some(#value);)
                    }
                    _ => return Err(unknown(&pair.path, &key)),
                };
                arguments.settings.push(setting);
            }
            Meta::List(list) => return Err(unknown(&list.path, &key)),
        }
    }
    Ok(arguments)
}

/// `environments = ["production", "staging"]`, or a constant such as `NOT_PRODUCTION` of type
/// `&'static [&'static str]`. A list written in place is borrowed, so both give the spec a slice.
fn environments(value: Expr) -> syn::Result<Expr> {
    match value {
        Expr::Array(_) => Ok(syn::parse_quote!(&#value)),
        Expr::Lit(_) => {
            Err(syn::Error::new_spanned(&value, "environments is a list of names: `environments = [\"production\"]`"))
        }
        other => Ok(other),
    }
}

/// `retry_on = [Error, Timeout]`.
fn retry_on(value: &Expr) -> syn::Result<TokenStream> {
    let Expr::Array(array) = value else {
        return Err(syn::Error::new_spanned(value, "write retry_on as a list: `retry_on = [Error, Timeout]`"));
    };
    let mut kinds = Vec::new();
    for element in &array.elems {
        let kind: Ident = syn::parse2(quote!(#element))
            .map_err(|_| syn::Error::new_spanned(element, "retry_on lists Error, Timeout or Crash"))?;
        if !["Error", "Timeout", "Crash"].contains(&kind.to_string().as_str()) {
            return Err(syn::Error::new_spanned(
                element,
                "retry_on lists Error, Timeout or Crash; a panic is never retried",
            ));
        }
        kinds.push(quote!(::downbeat::RetryOn::#kind));
    }
    Ok(quote!(limits.retry_on = ::downbeat::__private::RetryOnSet::of(&[#(#kinds),*]);))
}

/// The attribute's arguments that say what the task is rather than how it runs.
const NOT_LIMITS: &[&str] =
    &["dates", "environments", "if_changed", "latest_date_only", "name", "not_after", "not_before"];

fn unknown(path: &syn::Path, key: &str) -> syn::Error {
    let mut limits: Vec<&str> =
        FLAGS.iter().chain(VALUES).copied().filter(|known| !NOT_LIMITS.contains(known)).collect();
    limits.sort_unstable();
    syn::Error::new_spanned(
        path,
        format!("`{key}` is not a task option; limits: {}; also: {}", limits.join(", "), NOT_LIMITS.join(", ")),
    )
}

/// The function that builds the task's limits from the defaults.
pub(crate) fn limits_function(arguments: &Arguments) -> TokenStream {
    let settings = &arguments.settings;
    quote! {
        fn __limits() -> ::downbeat::__private::Limits {
            #[allow(unused_imports)]
            use ::downbeat::DurationExt as _;
            #[allow(unused_mut)]
            let mut limits = ::downbeat::__private::Limits::DEFAULT;
            #(#settings)*
            limits
        }
    }
}
