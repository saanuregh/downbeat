//! The arguments of `#[job(…)]` and `#[program(…)]`: policies, the job's name, its dates, and the
//! `declare_job!` declaration it serves.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, Ident, LitStr, Meta, Token};

/// What the attribute says.
#[derive(Default)]
pub(crate) struct Arguments {
    pub(crate) name: Option<LitStr>,
    /// For `one_per = field`: the field.
    pub(crate) one_per: Option<Ident>,
    /// `one_per` or `one_at_a_time` chooses the turn, which the preset then must leave alone.
    pub(crate) sets_turn: bool,
    /// Statements that set the policies on `policy`.
    pub(crate) settings: Vec<TokenStream>,
    pub(crate) preset: Option<Expr>,
    /// For `serves = path`: the `declare_job!` declaration whose name and input must match the job.
    pub(crate) serves: Option<syn::Path>,
    /// `latest_date_only`, with where it was written, for an error on an undated function.
    pub(crate) latest_date_only: Option<syn::Path>,
    /// `dates = rule`: the function that says which dates the job has.
    pub(crate) dates: Option<Expr>,
    /// `not_before = rule`: the function that says when a date's run may start.
    pub(crate) not_before: Option<Expr>,
    /// `not_after = rule`: the function that says by when a date's runs must start.
    pub(crate) not_after: Option<Expr>,
    /// `environments = ["production"]`, or a constant list: the only environments the job exists in.
    pub(crate) environments: Option<Expr>,
    /// `if_changed`: skip a run whose input is the one the job last succeeded on. Kept with where
    /// it was written, for an error on a function with no input.
    pub(crate) if_changed: Option<syn::Path>,
}

const FLAGS: &[&str] = &["if_changed", "latest_date_only", "one_at_a_time", "supports_dry_run"];
const VALUES: &[&str] = &[
    "dates",
    "not_before",
    "not_after",
    "environments",
    "name",
    "preset",
    "serves",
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
    "max_memory",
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
                    "supports_dry_run" => quote!(policy.supports_dry_run = true;),
                    "one_at_a_time" => {
                        refuse_both_turns(&path, &seen)?;
                        arguments.sets_turn = true;
                        quote!(policy.turn = ::downbeat::Turn::OneAtATime;)
                    }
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
                    "preset" => {
                        arguments.preset = Some(value);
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
                    "serves" => {
                        let path = syn::parse2(quote!(#value)).map_err(|_| {
                            syn::Error::new_spanned(
                                &value,
                                "serves names a declare_job! declaration: `serves = shared::send_report`",
                            )
                        })?;
                        arguments.serves = Some(path);
                        continue;
                    }
                    "one_per" => {
                        refuse_both_turns(&pair.path, &seen)?;
                        let field: Ident = syn::parse2(quote!(#value)).map_err(|_| {
                            syn::Error::new_spanned(&value, "one_per names a field of the input: `one_per = broker_id`")
                        })?;
                        let text = field.to_string();
                        arguments.one_per = Some(field);
                        arguments.sets_turn = true;
                        quote!(policy.turn = ::downbeat::Turn::OnePer(::downbeat::__private::one_per_field(#text));)
                    }
                    "queue" => quote!(policy.queue = #value;),
                    "priority" => quote!(policy.priority = #value;),
                    "timeout" => quote!(policy.timeout = #value;),
                    "kill_grace" => quote!(policy.kill_grace = ::core::option::Option::Some(#value);),
                    "attempts" => quote!(policy.attempts = #value;),
                    "backoff" => quote!(policy.backoff = ::downbeat::Backoff::from(#value);),
                    "retry_on" => retry_on(&value)?,
                    "recheck_every" => quote!(policy.recheck_every = #value;),
                    "give_up_after" => quote!(policy.give_up_after = #value;),
                    "max_memory" => quote!(policy.max_memory = ::core::option::Option::Some(#value);),
                    "keep_runs_for" => quote!(policy.keep_runs_for = #value;),
                    "keep_runs_at_most" => quote!(policy.keep_runs_at_most = ::core::option::Option::Some(#value);),
                    "expect_success_every" => {
                        quote!(policy.expect_success_every = ::core::option::Option::Some(#value);)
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

/// `one_per` and `one_at_a_time` each choose the turn, so with both one would silently lose.
fn refuse_both_turns(path: &syn::Path, seen: &[String]) -> syn::Result<()> {
    if seen.iter().any(|key| key == "one_per") && seen.iter().any(|key| key == "one_at_a_time") {
        return Err(syn::Error::new_spanned(
            path,
            "set one_per or one_at_a_time, not both: one_at_a_time already keeps every run of the job apart",
        ));
    }
    Ok(())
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
            .map_err(|_| syn::Error::new_spanned(element, "retry_on lists Error, Timeout, Crash or OutOfMemory"))?;
        if !["Error", "Timeout", "Crash", "OutOfMemory"].contains(&kind.to_string().as_str()) {
            return Err(syn::Error::new_spanned(
                element,
                "retry_on lists Error, Timeout, Crash or OutOfMemory; a panic is never retried",
            ));
        }
        kinds.push(quote!(::downbeat::RetryOn::#kind));
    }
    Ok(quote!(policy.retry_on = ::downbeat::RetryOnSet::of(&[#(#kinds),*]);))
}

/// The attribute's arguments that say what the job is rather than how it runs.
const NOT_POLICIES: &[&str] =
    &["dates", "environments", "if_changed", "latest_date_only", "name", "not_after", "not_before", "preset", "serves"];

fn unknown(path: &syn::Path, key: &str) -> syn::Error {
    let mut policies: Vec<&str> =
        FLAGS.iter().chain(VALUES).copied().filter(|known| !NOT_POLICIES.contains(known)).collect();
    policies.sort_unstable();
    syn::Error::new_spanned(
        path,
        format!("`{key}` is not a job option; policies: {}; also: {}", policies.join(", "), NOT_POLICIES.join(", ")),
    )
}

/// The function that builds the job's policy. When the attribute chooses the turn and names a
/// preset, the preset must leave the turn at its default, checked as the crate compiles, because
/// the attribute's turn would otherwise silently replace the preset's.
pub(crate) fn policy_function(arguments: &Arguments) -> TokenStream {
    let base = arguments.preset.as_ref().map_or_else(|| quote!(::downbeat::Policy::DEFAULT), |preset| quote!(#preset));
    let settings = &arguments.settings;
    let preset_leaves_the_turn = match &arguments.preset {
        Some(preset) if arguments.sets_turn => quote_spanned! {preset.span()=>
            const _: () = ::core::assert!(
                ::core::matches!((#preset).turn, ::downbeat::Turn::SameWork),
                "the preset already sets the turn, which one_per or one_at_a_time would replace: set the turn in one place"
            );
        },
        _ => TokenStream::new(),
    };
    quote! {
        fn __policy() -> ::downbeat::Policy {
            #preset_leaves_the_turn
            #[allow(unused_imports)]
            use ::downbeat::{BytesExt as _, DurationExt as _};
            #[allow(unused_mut)]
            let mut policy: ::downbeat::Policy = #base;
            #(#settings)*
            policy
        }
    }
}
