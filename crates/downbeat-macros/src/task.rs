//! `#[task]` and `#[program]`: a function becomes a handle that implements `downbeat::Task`. The
//! program path's own signature and parts are in [`crate::program`].

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{FnArg, GenericArgument, ItemFn, PathArguments, ReturnType, Type};

use crate::limits::{self, Arguments, Rule};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Function,
    Program,
}

/// The parts of the function's signature the engine cares about.
pub(crate) struct Signature {
    /// It takes `date: ForDate`: the task is dated.
    pub(crate) dated: bool,
    /// It takes `dry_run: DryRun`: the task supports dry runs.
    pub(crate) dry_run: bool,
    pub(crate) input: Option<Type>,
    /// It takes `state: &S`: the definition's state, `S`.
    pub(crate) state: Option<Type>,
    pub(crate) output: Type,
}

pub(crate) fn expand(attribute: TokenStream, item: TokenStream, kind: Kind) -> syn::Result<TokenStream> {
    let arguments = limits::parse(attribute)?;
    let function: ItemFn = syn::parse2(item)?;
    let signature = match kind {
        Kind::Function => function_signature(&function)?,
        Kind::Program => crate::program::program_signature(&function)?,
    };
    if !function.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(&function.sig.generics, "a task function cannot be generic"));
    }
    if let Some(path) = &arguments.latest_date_only
        && !signature.dated
    {
        return Err(syn::Error::new_spanned(
            path,
            "latest_date_only needs a dated task: give the function a `date: ForDate` parameter",
        ));
    }
    if let Some(path) = &arguments.if_changed
        && signature.input.is_none()
    {
        return Err(syn::Error::new_spanned(
            path,
            "if_changed needs a task that takes an input; with none, every run is the same",
        ));
    }
    if let Some((path, _)) = &arguments.accepts
        && signature.input.is_none()
    {
        return Err(syn::Error::new_spanned(
            path,
            "accepts needs a task that takes an input; it tests the input, and with none there is nothing to test",
        ));
    }

    let handle = &function.sig.ident;
    let visibility = &function.vis;
    let is = |attribute: &&syn::Attribute, names: &[&str]| names.iter().any(|name| attribute.path().is_ident(name));
    let conditions: Vec<_> = function.attrs.iter().filter(|a| is(a, &["cfg"])).collect();
    let handle_attributes: Vec<_> = function.attrs.iter().filter(|a| is(a, &["doc", "allow", "deprecated"])).collect();
    let name = arguments.name.as_ref().map_or_else(|| handle.to_string(), syn::LitStr::value);
    let input_type = signature.input.clone().unwrap_or_else(|| syn::parse_quote!(()));
    let output_type = &signature.output;
    let limits_function = limits::limits_function(&arguments);

    let mut call = function.clone();
    call.sig.ident = format_ident!("call");
    call.vis = syn::Visibility::Inherited;
    call.attrs.retain(|attribute| !is(&attribute, &["doc", "cfg", "deprecated"]));
    // The macro fixes the signature (the input by value), and a task no pipeline names leaves its
    // function unused; `check` reports that instead.
    call.attrs.push(syn::parse_quote!(#[allow(
        dead_code,
        unknown_lints,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl
    )]));

    let facts = own_facts(&arguments);
    let date_kind = if signature.dated { quote!(::downbeat::Dated) } else { quote!(::downbeat::Undated) };
    let marker_impls = marker_impls(handle, &conditions, signature.dated, signature.dry_run);
    let erased = match kind {
        Kind::Function => function_parts(&function, &signature, &input_type, output_type, &facts),
        Kind::Program => crate::program::program_parts(&function, &signature, &input_type, &facts),
    };
    let runs_with = runs_with(handle, signature.state.as_ref(), kind);
    let parents = parents_impl(handle, &conditions, &output_type, &name);

    let documentation = format!("The `{name}` task. Refer to it by this handle in pipelines.");
    Ok(quote! {
        #(#conditions)*
        #(#handle_attributes)*
        #[doc = #documentation]
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #visibility struct #handle;

        #(#conditions)*
        #[allow(deprecated)]
        impl #handle {
            /// The task's function, as written. Private, so a product calls it only through the
            /// engine or `.test`.
            #call

            #limits_function
        }

        #(#conditions)*
        #[allow(deprecated)]
        #erased

        #(#conditions)*
        #[allow(deprecated)]
        #runs_with

        #(#conditions)*
        ::downbeat::__private::inventory::submit! {
            ::downbeat::__private::CompiledTask { name: #name }
        }

        #(#conditions)*
        #[allow(deprecated)]
        impl ::downbeat::Task for #handle {
            type Input = #input_type;
            type Output = #output_type;
            type Date = #date_kind;
            const NAME: &'static str = #name;
        }

        #parents

        #marker_impls
    })
}

/// `Parents` for the task's own output only, so a child that takes another type gets `Parents`'
/// message, which names `.map`, rather than a type mismatch.
fn parents_impl(
    handle: &syn::Ident,
    conditions: &[&syn::Attribute],
    output_type: &impl quote::ToTokens,
    name: &impl quote::ToTokens,
) -> TokenStream {
    quote! {
        #(#conditions)*
        #[allow(deprecated)]
        impl ::downbeat::Parents<#output_type> for #handle {
            fn into_link(self) -> ::downbeat::__private::LinkSpec {
                ::downbeat::__private::one_parent(#name)
            }
        }
    }
}

/// The marker traits the typed starts and `TestRun` ask for: `DatedTask` or `UndatedTask`, and
/// `SupportsDryRun` for a task whose function takes `dry_run: DryRun`.
fn marker_impls(
    handle: &syn::Ident,
    conditions: &[&syn::Attribute],
    dated: bool,
    supports_dry_run: bool,
) -> TokenStream {
    let date_kind = if dated { quote!(::downbeat::DatedTask) } else { quote!(::downbeat::UndatedTask) };
    let dry_run = supports_dry_run.then(|| {
        quote! {
            #(#conditions)*
            #[allow(deprecated)]
            impl ::downbeat::SupportsDryRun for #handle {}
        }
    });
    quote! {
        #(#conditions)*
        #[allow(deprecated)]
        impl #date_kind for #handle {}

        #dry_run
    }
}

/// The calls that give the task's spec what its attribute says the task is: `latest_date_only`,
/// its `dates` and `accepts` rules, each with its name, and `if_changed`. Whether it is dated comes
/// from its `Task::Date`.
fn own_facts(arguments: &Arguments) -> TokenStream {
    let latest_date_only = arguments.latest_date_only.is_some().then(|| quote!(.latest_date_only()));
    let dates_rule = arguments.dates.as_ref().map(|Rule { path, name }| quote!(.with_dates::<Self, _>(#path, #name)));
    let accepts_rule =
        arguments.accepts.as_ref().map(|(_, Rule { path, name })| quote!(.with_accepts::<Self>(#path, #name)));
    let if_changed = arguments.if_changed.is_some().then(|| quote!(.if_changed()));
    quote!(#latest_date_only #dates_rule #accepts_rule #if_changed)
}

/// Where a dated task's `date: ForDate` and a task's `dry_run: DryRun` go, said wherever another
/// place is used.
const TASK_PLACES: Places = Places {
    date: "a dated task takes `date: ForDate` right after `run: Run`, by value",
    dry_run: "a task takes `dry_run: DryRun` right after `run: Run` and its date, by value",
};

/// Where the parameters the engine gives (the date and the dry-run flag) go, for an error naming
/// the place of one written elsewhere.
pub(crate) struct Places {
    pub(crate) date: &'static str,
    pub(crate) dry_run: &'static str,
}

/// `async fn name(run: Run, date: ForDate, dry_run: DryRun, input: In, state: &S) ->
/// TaskResult<Out>`, with the date, the dry-run flag, the input and the state optional.
fn function_signature(function: &ItemFn) -> syn::Result<Signature> {
    if function.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            function.sig.fn_token,
            "a #[task] function is async; a #[program] function is not",
        ));
    }
    let mut parameters = function.sig.inputs.iter().peekable();
    match parameters.next() {
        Some(FnArg::Typed(first)) if last_segment(&first.ty).is_some_and(|segment| segment == "Run") => {}
        _ => {
            return Err(syn::Error::new_spanned(
                &function.sig,
                "a task function takes `run: Run` first, then `date: ForDate` if it is dated, then `dry_run: DryRun` \
                 if it honours dry runs, then its input (if any), then the definition's state by reference (if it \
                 takes it)",
            ));
        }
    }
    let dated = parameters.next_if(|parameter| is_date_by_value(parameter)).is_some();
    let dry_run = parameters.next_if(|parameter| is_dry_run_by_value(parameter)).is_some();
    let (input, state) = input_and_state(parameters, &TASK_PLACES)?;
    let output = result_output(&function.sig.output, "TaskResult")?;
    Ok(Signature { dated, dry_run, input, state, output })
}

/// A parameter of type `ForDate`, by value: the task is dated.
pub(crate) fn is_date_by_value(parameter: &FnArg) -> bool {
    matches!(parameter, FnArg::Typed(typed) if is_date(&typed.ty))
}

/// `ForDate`, recognised by its last path segment, as `Run` is.
fn is_date(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment == "ForDate")
}

/// A parameter of type `DryRun`, by value: the task supports dry runs.
pub(crate) fn is_dry_run_by_value(parameter: &FnArg) -> bool {
    matches!(parameter, FnArg::Typed(typed) if is_dry_run(&typed.ty))
}

/// `DryRun`, recognised by its last path segment, as `ForDate` is.
fn is_dry_run(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment == "DryRun")
}

/// The input, by value, then the definition's state, by shared reference, each optional.
pub(crate) fn input_and_state<'a>(
    parameters: impl Iterator<Item = &'a FnArg>,
    places: &Places,
) -> syn::Result<(Option<Type>, Option<Type>)> {
    let mut input = None;
    let mut state: Option<Type> = None;
    for parameter in parameters {
        let FnArg::Typed(typed) = parameter else {
            return Err(syn::Error::new_spanned(parameter, "a task is a free function, not a method"));
        };
        let given = match &*typed.ty {
            Type::Reference(reference) => &*reference.elem,
            ty => ty,
        };
        if is_date(given) {
            return Err(syn::Error::new_spanned(&typed.ty, places.date));
        }
        if is_dry_run(given) {
            return Err(syn::Error::new_spanned(&typed.ty, places.dry_run));
        }
        match &*typed.ty {
            Type::Reference(reference) => {
                if reference.mutability.is_some() {
                    return Err(syn::Error::new_spanned(reference, "the state is shared: take it as `&S`"));
                }
                if state.is_some() {
                    return Err(syn::Error::new_spanned(
                        reference,
                        "a task takes at most one reference, the definition's state (`state: &S`); \
                         put what else it needs in that state",
                    ));
                }
                state = Some((*reference.elem).clone());
            }
            ty if input.is_none() && state.is_none() => input = Some(ty.clone()),
            ty => {
                return Err(syn::Error::new_spanned(
                    ty,
                    "a task or program takes one input, by value, before the state; a task with several parents takes them as one tuple",
                ));
            }
        }
    }
    Ok((input, state))
}

/// The task's `RunsWith<S>`: for every `S` when it takes no state, and for its own `S` alone when
/// it takes `&S`. Its spec's body is `__execute`, given the definition's state when it takes it.
fn runs_with(handle: &syn::Ident, state: Option<&Type>, kind: Kind) -> TokenStream {
    let lazy = |ty: TokenStream| quote!(::downbeat::__private::Arc<::downbeat::__private::LazyState<#ty>>);
    match (kind, state) {
        (Kind::Program, _) => {
            let lazy = lazy(quote!(__S));
            quote! {
                impl<__S> ::downbeat::RunsWith<__S> for #handle {
                    fn spec(_state: &#lazy) -> ::downbeat::__private::TaskSpec {
                        Self::__spec()
                    }
                }
            }
        }
        (Kind::Function, None) => {
            let lazy = lazy(quote!(__S));
            quote! {
                impl<__S> ::downbeat::RunsWith<__S> for #handle {
                    fn spec(_state: &#lazy) -> ::downbeat::__private::TaskSpec {
                        Self::__spec(::downbeat::__private::Arc::new(Self::__execute))
                    }
                }
            }
        }
        (Kind::Function, Some(state)) => {
            let lazy = lazy(quote!(#state));
            quote! {
                impl ::downbeat::RunsWith<#state> for #handle {
                    fn spec(state: &#lazy) -> ::downbeat::__private::TaskSpec {
                        let state = ::downbeat::__private::Arc::clone(state);
                        Self::__spec(::downbeat::__private::Arc::new(
                            move |run: ::downbeat::Run, input: ::downbeat::__private::Value| {
                                Self::__execute(run, input, ::downbeat::__private::Arc::clone(&state))
                            },
                        ))
                    }
                }
            }
        }
    }
}

/// `Out` from a return type written as `Wrapper<Out>`.
fn result_output(output: &ReturnType, wrapper: &str) -> syn::Result<Type> {
    let message = format!("the function must return `{wrapper}<Output>`");
    let ReturnType::Type(_, ty) = output else {
        return Err(syn::Error::new_spanned(output, message));
    };
    let Type::Path(path) = &**ty else {
        return Err(syn::Error::new_spanned(ty, message));
    };
    let segment = path.path.segments.last().ok_or_else(|| syn::Error::new_spanned(ty, &message))?;
    if segment.ident != wrapper {
        return Err(syn::Error::new_spanned(ty, message));
    }
    match &segment.arguments {
        PathArguments::AngleBracketed(generics) => match generics.args.first() {
            Some(GenericArgument::Type(output)) => Ok(output.clone()),
            _ => Err(syn::Error::new_spanned(ty, message)),
        },
        _ => Err(syn::Error::new_spanned(ty, message)),
    }
}

fn last_segment(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// The function's doc comment, as an `Option<&'static str>` expression.
pub(crate) fn description(function: &ItemFn) -> TokenStream {
    crate::doc::doc_text(&function.attrs)
        .map_or_else(|| quote!(::core::option::Option::None), |text| quote!(::core::option::Option::Some(#text)))
}

fn function_parts(
    function: &ItemFn,
    signature: &Signature,
    input_type: &Type,
    output_type: &Type,
    facts: &TokenStream,
) -> TokenStream {
    let handle = &function.sig.ident;
    let description = description(function);
    let visibility = &function.vis;
    let (decode, input_argument, input_parameter) = if signature.input.is_some() {
        (
            quote!(let __input: #input_type = ::downbeat::__private::decode_input(__input)?;),
            quote!(__input,),
            quote!(input: #input_type,),
        )
    } else {
        (quote!(let _ = __input;), quote!(), quote!())
    };
    // `.test` hands the input to `test_call`, which gives it back as the run would receive it.
    let (test_input, test_input_value, test_input_parameter) = if signature.input.is_some() {
        (quote!(input,), quote!(&input), quote!(input))
    } else {
        (quote!(), quote!(&()), quote!(_))
    };
    let (test_date, run_date, date_argument) = if signature.dated {
        (
            quote!(let __date = ::downbeat::__private::test_date(run);),
            quote!(let __date = ::downbeat::__private::run_date(&run)?;),
            quote!(__date,),
        )
    } else {
        (quote!(), quote!(), quote!())
    };
    let (test_dry_run, run_dry_run, dry_run_argument, dry_run_fact) = if signature.dry_run {
        (
            quote!(let __dry_run = ::downbeat::__private::test_dry_run(run);),
            quote!(let __dry_run = ::downbeat::__private::run_dry_run(&run);),
            quote!(__dry_run,),
            quote!(.supports_dry_run()),
        )
    } else {
        (quote!(), quote!(), quote!(), quote!())
    };
    // A task that takes `&S` is tested with a `TestRun` holding an `S`; one that takes none, with any.
    let (test_generics, test_state_type, test_state, state_parameter, state_get, state_argument) = match &signature
        .state
    {
        Some(state) => (
            quote!(<__S: ::downbeat::testing::TestState<#state>>),
            quote!(__S),
            quote!(let __state = ::downbeat::testing::TestState::<#state>::state(::downbeat::__private::test_state(run));),
            quote!(__state: ::downbeat::__private::Arc<::downbeat::__private::LazyState<#state>>,),
            quote!(let __state = __state.get().await?;),
            quote!(__state),
        ),
        None => (quote!(<__S>), quote!(__S), quote!(), quote!(), quote!(), quote!()),
    };
    let test_documentation = if signature.dated {
        "Calls the function directly, in this process, for a test, with the settings of `run`, \
         and returns how the run would end. The input and output go through JSON and the stored \
         value limit as in production. Read what the function did from `run`, made with \
         `TestRun::dated(task, date)`, afterwards."
    } else {
        "Calls the function directly, in this process, for a test, with the settings of `run`, \
         and returns how the run would end. The input and output go through JSON and the stored \
         value limit as in production. Read what the function did from `run` afterwards."
    };

    quote! {
        impl #handle {
            // A boxed future, not an `async fn`, so a missing state is reported once, at the call:
            // an `async fn`'s future carries the bound and repeats the error at the `.await`.
            #[doc = #test_documentation]
            #visibility fn test #test_generics (
                self,
                run: &::downbeat::testing::TestRun<Self, #test_state_type>,
                #input_parameter
            ) -> ::core::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = ::downbeat::Outcome<#output_type>> + '_>> {
                #test_date
                #test_dry_run
                #test_state
                let run = ::downbeat::__private::test_run(run);
                let asked_to_stop = ::downbeat::__private::asked_to_stop(&run);
                ::std::boxed::Box::pin(async move {
                    ::downbeat::__private::test_call(#test_input_value, asked_to_stop, |#test_input_parameter| {
                        Self::call(run, #date_argument #dry_run_argument #test_input #state_argument)
                    })
                    .await
                })
            }

            fn __execute(
                run: ::downbeat::Run,
                __input: ::downbeat::__private::Value,
                #state_parameter
            ) -> ::downbeat::__private::BoxFuture<'static, ::downbeat::TaskResult<::downbeat::__private::Value>> {
                ::std::boxed::Box::pin(async move {
                    #run_date
                    #run_dry_run
                    #decode
                    #state_get
                    let output = Self::call(run, #date_argument #dry_run_argument #input_argument #state_argument).await?;
                    ::downbeat::__private::encode_output(&output)
                })
            }

            fn __spec(body: ::downbeat::__private::FunctionBody) -> ::downbeat::__private::TaskSpec {
                ::downbeat::__private::TaskSpec::function::<Self>(#description, Self::__limits(), body)
                #facts
                #dry_run_fact
            }
        }
    }
}
