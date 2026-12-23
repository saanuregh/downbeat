//! `#[task]`: a function becomes a handle that implements `downbeat::Task`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt as _;
use syn::{FnArg, GenericArgument, ItemFn, PathArguments, ReturnType, Type};

use crate::arguments;

/// The parts of the function's signature the engine cares about.
struct Signature {
    /// It takes `run: Run`.
    takes_run: bool,
    /// It takes `date: ForDate`: the function reads its run's date.
    reads_date: bool,
    /// It takes `dry_run: DryRun`: the task supports dry runs.
    dry_run: bool,
    input: Option<Type>,
    /// It takes `state: &S`: the definition's state, `S`.
    state: Option<Type>,
    output: Type,
}

pub(crate) fn expand(attribute: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let arguments = arguments::parse(attribute)?;
    let function: ItemFn = syn::parse2(item)?;
    let signature = function_signature(&function)?;
    if !function.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(&function.sig.generics, "a task function cannot be generic"));
    }
    let handle = &function.sig.ident;
    let visibility = &function.vis;
    let is = |attribute: &&syn::Attribute, names: &[&str]| names.iter().any(|name| attribute.path().is_ident(name));
    let conditions: Vec<_> = function.attrs.iter().filter(|a| is(a, &["cfg"])).collect();
    let handle_attributes: Vec<_> = function.attrs.iter().filter(|a| is(a, &["doc", "allow", "deprecated"])).collect();
    // A raw identifier such as `r#match` names the task `match`, the word a person types.
    let name = arguments.name.as_ref().map_or_else(|| handle.unraw().to_string(), syn::LitStr::value);
    let input_type = signature.input.clone().unwrap_or_else(|| syn::parse_quote!(()));
    let output_type = &signature.output;

    let mut call = function.clone();
    call.sig.ident = format_ident!("call");
    call.vis = syn::Visibility::Inherited;
    call.attrs.retain(|attribute| !is(&attribute, &["doc", "cfg", "deprecated"]));
    // The macro fixes the signature (the input by value), and a task no pipeline names leaves its
    // function unused. Inserted first so any `#[expect(…)]` on the function is not silenced by a
    // trailing `#[allow(…)]`.
    call.attrs.insert(
        0,
        syn::parse_quote!(#[allow(
            dead_code,
            unknown_lints,
            clippy::needless_pass_by_value,
            clippy::unused_async,
            clippy::unused_async_trait_impl
        )]),
    );

    let marker_impls = marker_impls(handle, &conditions, signature.dry_run);
    let erased = function_parts(&function, &signature, &input_type, output_type);
    let runs_with = runs_with(handle, signature.state.as_ref());
    let parents = parents_impl(handle, &conditions, output_type, &name);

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
        }

        #(#conditions)*
        #[allow(deprecated)]
        #erased

        #(#conditions)*
        #[allow(deprecated)]
        #runs_with

        #(#conditions)*
        #[allow(deprecated)]
        impl ::downbeat::Task for #handle {
            type Input = #input_type;
            type Output = #output_type;
            const NAME: &'static str = #name;

            // Method lookup on the type as written picks `DerivedOutput` when the output implements
            // `TaskData`, and `SerdeOutput`, which answers nothing, otherwise.
            fn output_shape() -> ::downbeat::Shape {
                #[allow(unused_imports)]
                use ::downbeat::__private::{DerivedOutput as _, SerdeOutput as _};
                (&::downbeat::__private::OutputType::<#output_type>::new())
                    .output_shape()
                    .unwrap_or_else(::downbeat::__private::whole_shape::<Self>)
            }

            fn output_identity(__output: &#output_type) -> ::downbeat::__private::Value {
                #[allow(unused_imports)]
                use ::downbeat::__private::{DerivedOutput as _, SerdeOutput as _};
                (&::downbeat::__private::OutputType::<#output_type>::new())
                    .output_identity(__output)
                    .unwrap_or_else(|| ::downbeat::__private::whole_identity::<Self>(__output))
            }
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
    output_type: &Type,
    name: &impl quote::ToTokens,
) -> TokenStream {
    // A child that takes no input follows any task without `.map(|_| ())`. Skipped when the
    // output is `()`, which the impl above already covers, also when a macro passed it wrapped in
    // a group or parentheses; an alias of `()` would clash, a rare corner left to `.map`.
    let is_unit = is_unit_type(output_type);
    let ignored = (!is_unit).then(|| {
        quote! {
            #(#conditions)*
            #[allow(deprecated)]
            impl ::downbeat::Parents<()> for #handle {
                fn into_link(self) -> ::downbeat::__private::LinkSpec {
                    ::downbeat::__private::one_parent_ignored(#name)
                }
            }
        }
    });
    quote! {
        #(#conditions)*
        #[allow(deprecated)]
        impl ::downbeat::Parents<#output_type> for #handle {
            fn into_link(self) -> ::downbeat::__private::LinkSpec {
                ::downbeat::__private::one_parent(#name)
            }
        }
        #ignored
    }
}

/// Whether `ty` is `()`, seen through the groups and parentheses a macro may wrap it in.
fn is_unit_type(ty: &Type) -> bool {
    match ty {
        Type::Tuple(tuple) => tuple.elems.is_empty(),
        Type::Group(group) => is_unit_type(&group.elem),
        Type::Paren(paren) => is_unit_type(&paren.elem),
        _ => false,
    }
}

/// The marker trait `.dry_run()` on a typed start and `TestRun` ask for: `SupportsDryRun`, for a
/// task whose function takes `dry_run: DryRun`.
fn marker_impls(handle: &syn::Ident, conditions: &[&syn::Attribute], supports_dry_run: bool) -> TokenStream {
    let dry_run = supports_dry_run.then(|| {
        quote! {
            #(#conditions)*
            #[allow(deprecated)]
            impl ::downbeat::SupportsDryRun for #handle {}
        }
    });
    quote! { #dry_run }
}

// Where a task's `run: Run`, `date: ForDate` and `dry_run: DryRun` go, said wherever another place
// is used.
const RUN_PLACE: &str = "a task takes `run: Run` first, by value, and only when it uses it";
const DATE_PLACE: &str = "a task takes `date: ForDate` first, or right after `run: Run`, by value";
const DRY_RUN_PLACE: &str =
    "a task takes `dry_run: DryRun` right after `run: Run` and its date, each if it takes them, by value";

/// `async fn name(run: Run, date: ForDate, dry_run: DryRun, input: In, state: &S) ->
/// TaskResult<Out>`, each optional: the signature says what the function needs.
fn function_signature(function: &ItemFn) -> syn::Result<Signature> {
    if function.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(function.sig.fn_token, "a #[task] function is async"));
    }
    let mut parameters = function.sig.inputs.iter().peekable();
    let takes_run = parameters.next_if(|parameter| is_by_value(parameter, "Run")).is_some();
    let reads_date = parameters.next_if(|parameter| is_by_value(parameter, "ForDate")).is_some();
    let dry_run = parameters.next_if(|parameter| is_by_value(parameter, "DryRun")).is_some();
    let (input, state) = input_and_state(parameters)?;
    let output = result_output(&function.sig.output, "TaskResult")?;
    Ok(Signature { takes_run, reads_date, dry_run, input, state, output })
}

/// A parameter of the type named `name` (`ForDate` or `DryRun`), by value.
fn is_by_value(parameter: &FnArg, name: &str) -> bool {
    matches!(parameter, FnArg::Typed(typed) if is_named(&typed.ty, name))
}

/// A type recognised by its last path segment, as `Run` is.
fn is_named(ty: &Type, name: &str) -> bool {
    last_segment(ty).is_some_and(|segment| segment == name)
}

/// The input, by value, then the definition's state, by shared reference, each optional.
fn input_and_state<'a>(parameters: impl Iterator<Item = &'a FnArg>) -> syn::Result<(Option<Type>, Option<Type>)> {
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
        if is_named(given, "Run") {
            return Err(syn::Error::new_spanned(&typed.ty, RUN_PLACE));
        }
        if is_named(given, "ForDate") {
            return Err(syn::Error::new_spanned(&typed.ty, DATE_PLACE));
        }
        if is_named(given, "DryRun") {
            return Err(syn::Error::new_spanned(&typed.ty, DRY_RUN_PLACE));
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
                    "a task takes one input, by value, before the state; a task with several parents takes them as one tuple",
                ));
            }
        }
    }
    Ok((input, state))
}

/// The task's `RunsWith<S>`: for every `S` when it takes no state, and for its own `S` alone when
/// it takes `&S`. Its spec's body is `__execute`, given the definition's state when it takes it.
fn runs_with(handle: &syn::Ident, state: Option<&Type>) -> TokenStream {
    let lazy = |ty: TokenStream| quote!(::downbeat::__private::Arc<::downbeat::__private::LazyState<#ty>>);
    match state {
        None => {
            let lazy = lazy(quote!(__S));
            quote! {
                impl<__S> ::downbeat::RunsWith<__S> for #handle {
                    fn spec(_: &#lazy) -> ::downbeat::__private::TaskSpec {
                        Self::__spec(::downbeat::__private::Arc::new(Self::__execute))
                    }
                }
            }
        }
        Some(state) => {
            let lazy = lazy(quote!(#state));
            quote! {
                impl ::downbeat::RunsWith<#state> for #handle {
                    fn spec(__state: &#lazy) -> ::downbeat::__private::TaskSpec {
                        let __state = ::downbeat::__private::Arc::clone(__state);
                        Self::__spec(::downbeat::__private::Arc::new(
                            move |__run: ::downbeat::Run, __input: ::downbeat::__private::Value| {
                                Self::__execute(__run, __input, ::downbeat::__private::Arc::clone(&__state))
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
fn description(function: &ItemFn) -> TokenStream {
    crate::doc::doc_text(&function.attrs)
        .map_or_else(|| quote!(::core::option::Option::None), |text| quote!(::core::option::Option::Some(#text)))
}

/// The names the macro gives its own variables start with `__`: a task or type of a plain name, such as a
/// task named `run`, is a unit struct in scope, which a variable of that name would match instead of bind.
fn function_parts(function: &ItemFn, signature: &Signature, input_type: &Type, output_type: &Type) -> TokenStream {
    let handle = &function.sig.ident;
    let description = description(function);
    let visibility = &function.vis;
    let run_argument = if signature.takes_run { quote!(__run,) } else { quote!() };
    let (decode, input_argument, input_parameter) = if signature.input.is_some() {
        (
            quote!(let __input: #input_type = ::downbeat::__private::decode_input(__input)?;),
            quote!(__input,),
            quote!(__input: #input_type,),
        )
    } else {
        (quote!(let _ = __input;), quote!(), quote!())
    };
    // `.test` hands the input to `test_call`, which gives it back as the run would receive it.
    let (test_input, test_input_value, test_input_parameter) = if signature.input.is_some() {
        (quote!(__input,), quote!(&__input), quote!(__input))
    } else {
        (quote!(), quote!(&()), quote!(_))
    };
    let (test_date, run_date, date_argument, date_fact) = if signature.reads_date {
        (
            quote!(let __date = ::downbeat::__private::test_date(__run);),
            quote!(let __date = ::downbeat::__private::run_date(&__run);),
            quote!(__date,),
            quote!(.reads_date()),
        )
    } else {
        (quote!(), quote!(), quote!(), quote!())
    };
    let (test_dry_run, run_dry_run, dry_run_argument, dry_run_fact) = if signature.dry_run {
        (
            quote!(let __dry_run = ::downbeat::__private::test_dry_run(__run);),
            quote!(let __dry_run = ::downbeat::__private::run_dry_run(&__run);),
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
            quote!(let __state = ::downbeat::testing::TestState::<#state>::state(::downbeat::__private::test_state(__run));),
            quote!(__state: ::downbeat::__private::Arc<::downbeat::__private::LazyState<#state>>,),
            quote!(let __state = __state.get().await?;),
            quote!(__state),
        ),
        None => (quote!(<__S>), quote!(__S), quote!(), quote!(), quote!(), quote!()),
    };
    let test_documentation = "Calls the function directly, in this process, for a test, with the settings of the `TestRun`, \
         and returns how the run would end. The input and output go through JSON and the stored \
         value limit as in production. Read what the function did from the `TestRun` afterwards.";

    quote! {
        impl #handle {
            // A boxed future, not an `async fn`, so a missing state is reported once, at the call:
            // an `async fn`'s future carries the bound and repeats the error at the `.await`.
            #[doc = #test_documentation]
            #visibility fn test #test_generics (
                self,
                __run: &::downbeat::testing::TestRun<Self, #test_state_type>,
                #input_parameter
            ) -> ::core::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = ::downbeat::Outcome<#output_type>> + '_>> {
                #test_date
                #test_dry_run
                #test_state
                let __run = ::downbeat::__private::test_run(__run);
                let __asked_to_stop = ::downbeat::__private::asked_to_stop(&__run);
                ::std::boxed::Box::pin(async move {
                    ::downbeat::__private::test_call::<Self, _>(#test_input_value, __asked_to_stop, |#test_input_parameter| {
                        Self::call(#run_argument #date_argument #dry_run_argument #test_input #state_argument)
                    })
                    .await
                })
            }

            fn __execute(
                __run: ::downbeat::Run,
                __input: ::downbeat::__private::Value,
                #state_parameter
            ) -> ::downbeat::__private::BoxFuture<'static, ::downbeat::TaskResult<::downbeat::__private::Value>> {
                ::std::boxed::Box::pin(async move {
                    #run_date
                    #run_dry_run
                    #decode
                    #state_get
                    let __output = Self::call(#run_argument #date_argument #dry_run_argument #input_argument #state_argument).await?;
                    ::downbeat::__private::encode_output::<Self>(&__output)
                })
            }

            fn __spec(__body: ::downbeat::__private::FunctionBody) -> ::downbeat::__private::TaskSpec {
                ::downbeat::__private::TaskSpec::function::<Self>(#description, __body)
                #date_fact
                #dry_run_fact
            }
        }
    }
}
