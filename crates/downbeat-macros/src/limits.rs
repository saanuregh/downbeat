//! The arguments of `#[task(…)]` and `#[program(…)]`: limits, the task's name and its rules. A
//! limit written as a literal that cannot work is a compile error here; one written any other way,
//! such as a const, is left to `check`.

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
    /// `dates = rule`: the function that says which dates the task has, and when each may start.
    pub(crate) dates: Option<Rule>,
    /// `accepts = rule`: the function that says whether the task accepts a run's input. Kept with
    /// where it was written, for an error on a function with no input.
    pub(crate) accepts: Option<(syn::Path, Rule)>,
    /// `if_changed`: skip a run whose input is the one the task last succeeded on. Kept with where
    /// it was written, for an error on a function with no input.
    pub(crate) if_changed: Option<syn::Path>,
    /// `supports_dry_run`: the task implements `SupportsDryRun`.
    pub(crate) supports_dry_run: bool,
}

/// A rule the attribute names: the path of a function, and that function's own name, which is
/// shown wherever the rule has an effect.
pub(crate) struct Rule {
    pub(crate) path: syn::ExprPath,
    pub(crate) name: String,
}

const FLAGS: &[&str] = &["if_changed", "latest_date_only", "supports_dry_run"];
const VALUES: &[&str] = &[
    "accepts",
    "dates",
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
    let mut literals = Literals { one_attempt: true, retry_on: None, backoff: None };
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
                    "supports_dry_run" => {
                        arguments.supports_dry_run = true;
                        quote!(limits.supports_dry_run = true;)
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
                    "dates" => {
                        arguments.dates = Some(rule(&value, "dates")?);
                        continue;
                    }
                    "accepts" => {
                        arguments.accepts = Some((pair.path, rule(&value, "accepts")?));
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
                    _ => limit(&key, &value, &pair.path, &mut literals)?,
                };
                arguments.settings.push(setting);
            }
            Meta::List(list) => return Err(unknown(&list.path, &key)),
        }
    }
    literals.refuse_retries_with_one_attempt()?;
    Ok(arguments)
}

/// The statement that sets one limit, refusing a literal value that cannot work.
fn limit(key: &str, value: &Expr, path: &syn::Path, literals: &mut Literals) -> syn::Result<TokenStream> {
    Ok(match key {
        "queue" => queue(value)?,
        "priority" => quote!(limits.priority = #value;),
        "timeout" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.timeout = #value;)
        }
        "kill_grace" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.kill_grace = ::core::option::Option::Some(#value);)
        }
        "attempts" => {
            let attempts = integer(value);
            literals.one_attempt = attempts == Some(1);
            if attempts == Some(0) {
                return Err(syn::Error::new_spanned(
                    value,
                    "attempts must be 1 or more; a run's first call is its first attempt",
                ));
            }
            quote!(limits.attempts = #value;)
        }
        "backoff" => {
            refuse_backoff_above_its_max(value)?;
            literals.backoff = Some(path.clone());
            quote!(limits.backoff = ::downbeat::__private::Backoff::from(#value);)
        }
        "retry_on" => {
            literals.retry_on = Some(path.clone());
            retry_on(value)?
        }
        "recheck_every" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.recheck_every = #value;)
        }
        "give_up_after" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.give_up_after = #value;)
        }
        "keep_runs_for" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.keep_runs_for = #value;)
        }
        "keep_runs_at_most" => {
            if integer(value) == Some(0) {
                return Err(syn::Error::new_spanned(
                    value,
                    "keep_runs_at_most must be 1 or more; leave it out to keep runs for keep_runs_for alone",
                ));
            }
            quote!(limits.keep_runs_at_most = ::core::option::Option::Some(#value);)
        }
        "expect_success_every" => {
            refuse_zero_duration(value, key)?;
            quote!(limits.expect_success_every = ::core::option::Option::Some(#value);)
        }
        _ => return Err(unknown(path, key)),
    })
}

/// `queue = HEAVY`: the path of a `Queue` const, read in a const so a bad name fails to compile.
/// A string is refused, because a typo in one would make a queue that no worker serves.
fn queue(value: &Expr) -> syn::Result<TokenStream> {
    match value {
        Expr::Path(path) if path.qself.is_none() => Ok(quote! {
            limits.queue = {
                const QUEUE: ::downbeat::Queue = #path;
                QUEUE
            };
        }),
        Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(name), .. }) => {
            let name = name.value();
            let constant = name.to_uppercase().replace(|character: char| !character.is_ascii_alphanumeric(), "_");
            Err(syn::Error::new_spanned(
                value,
                format!(
                    "write queue as a `Queue` const, named once so a typo does not compile: \
                     `const {constant}: Queue = Queue::named(\"{name}\");` then `queue = {constant}`"
                ),
            ))
        }
        _ => Err(syn::Error::new_spanned(
            value,
            "write queue as the path of a `Queue` const: `const HEAVY: Queue = Queue::named(\"heavy\");` then \
             `queue = HEAVY`",
        )),
    }
}

/// A rule's value: the path of a named function, whose last segment is the rule's name.
fn rule(value: &Expr, key: &str) -> syn::Result<Rule> {
    match value {
        Expr::Path(path) if path.qself.is_none() => {
            let name = path.path.segments.last().map_or_else(String::new, |segment| segment.ident.to_string());
            Ok(Rule { path: path.clone(), name })
        }
        _ => Err(syn::Error::new_spanned(
            value,
            format!(
                "write {key} as the path of a named function, such as `{key} = trading_days`, not a closure or \
                 another expression: its name is shown wherever the rule has an effect"
            ),
        )),
    }
}

/// What the attribute writes as literals about retries, checked once every argument is read.
struct Literals {
    /// `attempts` is absent, so one, or written as the literal 1.
    one_attempt: bool,
    /// Where `retry_on` and `backoff` were written, if they were.
    retry_on: Option<syn::Path>,
    backoff: Option<syn::Path>,
}

impl Literals {
    /// Only a second attempt waits a backoff or reads `retry_on`, so with one (the default) they do
    /// nothing.
    fn refuse_retries_with_one_attempt(&self) -> syn::Result<()> {
        if !self.one_attempt {
            return Ok(());
        }
        for (key, path) in [("retry_on", &self.retry_on), ("backoff", &self.backoff)] {
            if let Some(path) = path {
                return Err(syn::Error::new_spanned(
                    path,
                    format!("{key} has no effect with one attempt; set attempts to 2 or more"),
                ));
            }
        }
        Ok(())
    }
}

/// The value of an integer literal, such as `3`; `None` for anything else.
fn integer(value: &Expr) -> Option<u128> {
    match value {
        Expr::Lit(syn::ExprLit { lit: syn::Lit::Int(literal), .. }) => literal.base10_parse().ok(),
        Expr::Paren(inner) => integer(&inner.expr),
        Expr::Group(inner) => integer(&inner.expr),
        _ => None,
    }
}

/// The seconds in a duration written as a literal through `DurationExt`, such as `30.seconds()`;
/// `None` for any other expression, such as a const.
fn literal_seconds(value: &Expr) -> Option<u128> {
    match value {
        Expr::MethodCall(call) if call.args.is_empty() && call.turbofish.is_none() => {
            let size = match call.method.to_string().as_str() {
                "seconds" => 1,
                "minutes" => 60,
                "hours" => 3600,
                "days" => 86_400,
                _ => return None,
            };
            integer(&call.receiver)?.checked_mul(size)
        }
        Expr::Paren(inner) => literal_seconds(&inner.expr),
        Expr::Group(inner) => literal_seconds(&inner.expr),
        _ => None,
    }
}

/// A zero duration ends every call at once, requeues a waiting run without a pause, fails every
/// queued run at once, or keeps nothing.
fn refuse_zero_duration(value: &Expr, key: &str) -> syn::Result<()> {
    if literal_seconds(value) == Some(0) {
        return Err(syn::Error::new_spanned(value, format!("{key} must be more than zero")));
    }
    Ok(())
}

/// `backoff = first..=max` with literal durations: the first delay may not be above the max.
fn refuse_backoff_above_its_max(value: &Expr) -> syn::Result<()> {
    let Expr::Range(range) = value else { return Ok(()) };
    let (Some(first), Some(max)) = (range.start.as_deref(), range.end.as_deref()) else { return Ok(()) };
    if let (Some(first_seconds), Some(max_seconds)) = (literal_seconds(first), literal_seconds(max))
        && first_seconds > max_seconds
    {
        return Err(syn::Error::new_spanned(
            value,
            format!(
                "backoff starts at {}, above its maximum of {}; write it first..=max",
                as_written(first),
                as_written(max)
            ),
        ));
    }
    Ok(())
}

/// A literal duration as the product wrote it, such as `2.hours()`, for an error.
fn as_written(value: &Expr) -> String {
    match value {
        Expr::MethodCall(call) => format!("{}.{}()", integer(&call.receiver).unwrap_or_default(), call.method),
        Expr::Paren(inner) => as_written(&inner.expr),
        Expr::Group(inner) => as_written(&inner.expr),
        _ => String::new(),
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
const NOT_LIMITS: &[&str] = &["accepts", "dates", "if_changed", "latest_date_only", "name"];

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

#[cfg(test)]
mod tests {
    use super::parse;
    use quote::quote;

    /// The error `#[task(…)]` gives for these arguments, if any.
    fn refused(attribute: proc_macro2::TokenStream) -> Option<String> {
        parse(attribute).err().map(|error| error.to_string())
    }

    #[test]
    fn a_literal_limit_that_cannot_work_is_refused() {
        let zero_attempts = "attempts must be 1 or more; a run's first call is its first attempt";
        assert_eq!(refused(quote!(attempts = 0)).as_deref(), Some(zero_attempts));
        for key in ["timeout", "kill_grace", "recheck_every", "give_up_after", "keep_runs_for", "expect_success_every"]
        {
            let key_ident = syn::Ident::new(key, proc_macro2::Span::call_site());
            for zero in [quote!(0.seconds()), quote!(0.minutes()), quote!(0.hours()), quote!((0.days()))] {
                let message = format!("{key} must be more than zero");
                assert_eq!(refused(quote!(#key_ident = #zero)), Some(message), "{key} = {zero}");
            }
            assert_eq!(refused(quote!(#key_ident = 1.seconds())), None, "{key}");
        }
        let at_most = "keep_runs_at_most must be 1 or more; leave it out to keep runs for keep_runs_for alone";
        assert_eq!(refused(quote!(keep_runs_at_most = 0)).as_deref(), Some(at_most));
        assert_eq!(
            refused(quote!(attempts = 2, backoff = 2.hours()..=10.minutes())).as_deref(),
            Some("backoff starts at 2.hours(), above its maximum of 10.minutes(); write it first..=max")
        );
        assert_eq!(refused(quote!(attempts = 2, backoff = 60.seconds()..=1.minutes())), None, "equal is fine");
    }

    #[test]
    fn retry_on_or_backoff_with_one_literal_attempt_is_refused() {
        let retry_on = "retry_on has no effect with one attempt; set attempts to 2 or more";
        let backoff = "backoff has no effect with one attempt; set attempts to 2 or more";
        assert_eq!(refused(quote!(retry_on = [Error])).as_deref(), Some(retry_on), "attempts absent: one");
        assert_eq!(refused(quote!(backoff = 1.minutes(), attempts = 1)).as_deref(), Some(backoff));
        assert_eq!(refused(quote!(attempts = 2, retry_on = [Error], backoff = 1.minutes())), None);
    }

    #[test]
    fn a_limit_that_is_not_a_literal_is_left_to_check() {
        assert_eq!(refused(quote!(attempts = NONE)), None);
        assert_eq!(refused(quote!(attempts = NONE, retry_on = [Error])), None);
        assert_eq!(refused(quote!(timeout = ZERO, keep_runs_at_most = NONE)), None);
        assert_eq!(refused(quote!(attempts = 2, backoff = FIRST..=MAX)), None);
        assert_eq!(refused(quote!(timeout = std::time::Duration::ZERO)), None);
    }

    #[test]
    fn a_rule_is_a_path_named_by_its_last_segment() {
        let arguments = parse(quote!(dates = calendars::trading_days, accepts = is_nse::<u8>)).unwrap();
        assert_eq!(arguments.dates.map(|rule| rule.name).as_deref(), Some("trading_days"));
        assert_eq!(arguments.accepts.map(|(_, rule)| rule.name).as_deref(), Some("is_nse"));
        let closure = refused(quote!(dates = |_| DateIs::open())).unwrap();
        assert!(closure.starts_with("write dates as the path of a named function"), "{closure}");
        let call = refused(quote!(accepts = make_rule())).unwrap();
        assert!(call.starts_with("write accepts as the path of a named function"), "{call}");
    }
}
