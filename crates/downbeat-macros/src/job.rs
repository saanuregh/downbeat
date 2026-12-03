//! `#[job]` and `#[command]`: a function becomes a handle that implements `downbeat::Job`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned as _;
use syn::{FnArg, GenericArgument, ItemFn, PathArguments, ReturnType, Type};

use crate::policy::{self, Arguments};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Function,
    Command,
}

/// The parts of the function's signature the engine cares about.
struct Signature {
    /// It takes `date: ForDate`: the job is dated.
    dated: bool,
    input: Option<Type>,
    dependencies: Vec<Type>,
    output: Type,
}

pub(crate) fn expand(attribute: TokenStream, item: TokenStream, kind: Kind) -> syn::Result<TokenStream> {
    let arguments = policy::parse(attribute)?;
    let function: ItemFn = syn::parse2(item)?;
    let signature = match kind {
        Kind::Function => function_signature(&function)?,
        Kind::Command => command_signature(&function)?,
    };
    if !function.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(&function.sig.generics, "a job function cannot be generic"));
    }
    if let Some(path) = &arguments.latest_date_only
        && !signature.dated
    {
        return Err(syn::Error::new_spanned(
            path,
            "latest_date_only needs a dated job: give the function a `date: ForDate` parameter",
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
    let policy_function = policy::policy_function(&arguments);
    let turn_value = turn_value(&arguments, &input_type);

    let mut call = function.clone();
    call.sig.ident = format_ident!("call");
    call.vis = syn::parse_quote!(pub);
    call.attrs.retain(|attribute| !is(&attribute, &["doc", "cfg", "deprecated"]));
    call.attrs.push(syn::parse_quote!(#[allow(unknown_lints, clippy::unused_async, clippy::unused_async_trait_impl)]));

    let dated = signature.dated.then(|| {
        let latest_date_only = arguments.latest_date_only.is_some();
        quote!(.dated(#latest_date_only))
    });
    let erased = match kind {
        Kind::Function => function_parts(&function, &signature, &input_type, output_type, &turn_value, dated.as_ref()),
        Kind::Command => command_parts(&function, &signature, &input_type, output_type, &turn_value, dated.as_ref()),
    };

    let serves =
        arguments.serves.as_ref().map(|declaration| serves_checks(declaration, &name, &input_type, &conditions));
    let documentation = format!("The `{name}` job. Refer to it by this handle in pipelines.");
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
            /// The job's function, as written.
            #[doc(hidden)]
            #call

            #policy_function
        }

        #(#conditions)*
        #[allow(deprecated)]
        #erased

        #(#conditions)*
        ::downbeat::__private::inventory::submit! {
            ::downbeat::__private::Registered { name: #name }
        }

        #serves

        #(#conditions)*
        #[allow(deprecated)]
        impl ::downbeat::Job for #handle {
            type Input = #input_type;
            type Output = #output_type;
            const NAME: &'static str = #name;

            fn spec() -> ::downbeat::__private::JobSpec {
                Self::__spec()
            }
        }
    })
}

/// For `serves = declaration`: fails to compile unless the `job_name!` declaration has this job's
/// name and input type, so a service's shared declaration cannot drift from the job.
fn serves_checks(
    declaration: &syn::Path,
    name: &str,
    input_type: &syn::Type,
    conditions: &[&syn::Attribute],
) -> TokenStream {
    // The message is a format string: braces in a pinned name must not read as placeholders.
    let shown = name.replace('{', "{{").replace('}', "}}");
    let message = format!("`{shown}` serves a job_name! declaration with another name; the names must be equal");
    quote_spanned! {declaration.span()=>
        #(#conditions)*
        const _: () = {
            #[allow(dead_code)]
            fn the_declared_input_is_the_job_input(
                __declared: <#declaration as ::downbeat::__private::JobName>::Input,
            ) -> #input_type {
                __declared
            }
            ::core::assert!(
                ::downbeat::__private::same_text(<#declaration as ::downbeat::__private::JobName>::NAME, #name),
                #message,
            );
        };
    }
}

/// Where a dated job's `date: ForDate` goes, said wherever another place is used.
const JOB_DATE_PLACE: &str = "a dated job takes `date: ForDate` right after `run: Run`, by value";
const COMMAND_DATE_PLACE: &str = "a dated #[command] takes `date: ForDate` first, by value, then its input";

/// `async fn name(run: Run, date: ForDate, input: In, dep: &Dep, …) -> JobResult<Out>`, with the
/// date and the input optional.
fn function_signature(function: &ItemFn) -> syn::Result<Signature> {
    if function.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            function.sig.fn_token,
            "a #[job] function is async; a #[command] function is not",
        ));
    }
    let mut parameters = function.sig.inputs.iter().peekable();
    match parameters.next() {
        Some(FnArg::Typed(first)) if last_segment(&first.ty).is_some_and(|segment| segment == "Run") => {}
        _ => {
            return Err(syn::Error::new_spanned(
                &function.sig,
                "a job function takes `run: Run` first, then `date: ForDate` if it is dated, then its input (if any), \
                 then dependencies by reference",
            ));
        }
    }
    let dated = parameters.next_if(|parameter| is_date_by_value(parameter)).is_some();
    let (input, dependencies) = inputs_and_dependencies(parameters, JOB_DATE_PLACE)?;
    let output = result_output(&function.sig.output, "JobResult")?;
    Ok(Signature { dated, input, dependencies, output })
}

/// `fn name(date: ForDate, input: In) -> Program<Out>`, with the date and the input optional.
fn command_signature(function: &ItemFn) -> syn::Result<Signature> {
    if function.sig.asyncness.is_some() {
        return Err(syn::Error::new_spanned(
            function.sig.asyncness,
            "a #[command] function only describes the program, so it is not async",
        ));
    }
    let mut parameters = function.sig.inputs.iter().peekable();
    let dated = parameters.next_if(|parameter| is_date_by_value(parameter)).is_some();
    let (input, dependencies) = inputs_and_dependencies(parameters, COMMAND_DATE_PLACE)?;
    if let Some(dependency) = dependencies.first() {
        return Err(syn::Error::new_spanned(
            dependency,
            "a #[command] function takes only its input; the program gets what it needs from its environment",
        ));
    }
    let output = result_output(&function.sig.output, "Program")?;
    Ok(Signature { dated, input, dependencies, output })
}

/// A parameter of type `ForDate`, by value: the job is dated.
fn is_date_by_value(parameter: &FnArg) -> bool {
    matches!(parameter, FnArg::Typed(typed) if is_date(&typed.ty))
}

/// `ForDate`, recognised by its last path segment, as `Run` is.
fn is_date(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment == "ForDate")
}

fn inputs_and_dependencies<'a>(
    parameters: impl Iterator<Item = &'a FnArg>,
    date_place: &str,
) -> syn::Result<(Option<Type>, Vec<Type>)> {
    let mut input = None;
    let mut dependencies = Vec::new();
    for parameter in parameters {
        let FnArg::Typed(typed) = parameter else {
            return Err(syn::Error::new_spanned(parameter, "a job is a free function, not a method"));
        };
        let date_elsewhere = match &*typed.ty {
            Type::Reference(reference) => is_date(&reference.elem),
            ty => is_date(ty),
        };
        if date_elsewhere {
            return Err(syn::Error::new_spanned(&typed.ty, date_place));
        }
        match &*typed.ty {
            Type::Reference(reference) => {
                if reference.mutability.is_some() {
                    return Err(syn::Error::new_spanned(reference, "dependencies are shared: take them as `&T`"));
                }
                dependencies.push((*reference.elem).clone());
            }
            ty if input.is_none() && dependencies.is_empty() => input = Some(ty.clone()),
            ty => {
                return Err(syn::Error::new_spanned(
                    ty,
                    "a job or command takes one input, by value, before its dependencies; a job with several parents takes them as one tuple",
                ));
            }
        }
    }
    Ok((input, dependencies))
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

fn turn_value(arguments: &Arguments, input_type: &Type) -> TokenStream {
    let Some(field) = &arguments.one_per else { return quote!(::core::option::Option::None) };
    quote! {
        ::core::option::Option::Some(|value: &::downbeat::__private::Value| {
            let input: #input_type = ::downbeat::__private::decode_value(value)?;
            ::downbeat::__private::field_text(&input.#field)
        })
    }
}

/// The function's doc comment, as an `Option<&'static str>` expression.
fn description(function: &ItemFn) -> TokenStream {
    crate::doc::doc_text(&function.attrs)
        .map_or_else(|| quote!(::core::option::Option::None), |text| quote!(::core::option::Option::Some(#text)))
}

fn function_parts(
    function: &ItemFn,
    signature: &Signature,
    input_type: &Type,
    output_type: &Type,
    turn_value: &TokenStream,
    dated: Option<&TokenStream>,
) -> TokenStream {
    let handle = &function.sig.ident;
    let description = description(function);
    let visibility = &function.vis;
    let dependency_names: Vec<_> =
        (0..signature.dependencies.len()).map(|index| format_ident!("__dependency_{index}")).collect();
    let dependency_types = &signature.dependencies;
    let test_dependency_names = test_parameter_names(dependency_types);
    let (decode, input_argument, input_parameter) = if signature.input.is_some() {
        (
            quote!(let __input: #input_type = ::downbeat::__private::decode_input(__input)?;),
            quote!(__input,),
            quote!(input: #input_type,),
        )
    } else {
        (quote!(let _ = __input;), quote!(), quote!())
    };
    let test_input = if signature.input.is_some() { quote!(input,) } else { quote!() };
    let (test_date, run_date, date_argument) = if signature.dated {
        (
            quote!(let __date = ::downbeat::__private::test_date(run);),
            quote!(let __date = ::downbeat::__private::run_date(&run)?;),
            quote!(__date,),
        )
    } else {
        (quote!(), quote!(), quote!())
    };
    let test_documentation = if signature.dated {
        "Calls the function directly, in this process, for a test, with the settings of `run`, \
         and returns how it ended. Read what the function did from `run` afterwards. Give the run \
         its date with `TestRun::new().for_date(…)`; without one this panics."
    } else {
        "Calls the function directly, in this process, for a test, with the settings of `run`, \
         and returns how it ended. Read what the function did from `run` afterwards."
    };

    quote! {
        impl #handle {
            #[doc = #test_documentation]
            #visibility async fn test(
                self,
                run: &::downbeat::testing::TestRun,
                #input_parameter
                #(#test_dependency_names: &#dependency_types),*
            ) -> ::downbeat::Outcome<#output_type> {
                #test_date
                let run = ::downbeat::__private::test_run(run);
                ::downbeat::Outcome::from(Self::call(run, #date_argument #test_input #(#test_dependency_names),*).await)
            }

            fn __execute(
                run: ::downbeat::Run,
                __input: ::downbeat::__private::Value,
                __dependencies: ::downbeat::__private::Arc<::downbeat::__private::Dependencies>,
            ) -> ::downbeat::__private::BoxFuture<'static, ::downbeat::JobResult<::downbeat::__private::Value>> {
                ::std::boxed::Box::pin(async move {
                    #run_date
                    #decode
                    #(let #dependency_names = __dependencies.get::<#dependency_types>().await?;)*
                    let output = Self::call(run, #date_argument #input_argument #(&*#dependency_names),*).await?;
                    ::downbeat::__private::encode_output(&output)
                })
            }

            fn __spec() -> ::downbeat::__private::JobSpec {
                ::downbeat::__private::JobSpec::function::<Self>(
                    #description,
                    Self::__policy(),
                    vec![#(::downbeat::__private::Dependency::of::<#dependency_types>()),*],
                    #turn_value,
                    Self::__execute,
                )
                #dated
            }
        }
    }
}

/// The generated `.test(…)`'s dependency parameters, named after their types as a reader would
/// name them (`&Exchange` is `exchange`), so editor hints and docs read as the function does. A
/// type without a plain name, a repeated name, or one that is taken or a keyword is named by its
/// position instead.
fn test_parameter_names(types: &[Type]) -> Vec<syn::Ident> {
    let mut taken = vec!["self".to_owned(), "run".to_owned(), "input".to_owned()];
    types
        .iter()
        .enumerate()
        .map(|(index, ty)| {
            let name = last_segment(ty).map(|segment| snake_case(&segment));
            match name.filter(|name| !taken.contains(name)).and_then(|name| syn::parse_str::<syn::Ident>(&name).ok()) {
                Some(ident) => {
                    taken.push(ident.to_string());
                    ident
                }
                None => format_ident!("dependency_{index}"),
            }
        })
        .collect()
}

/// `HttpClient` as `http_client`, `HTTPClient` too.
fn snake_case(name: &str) -> String {
    let characters: Vec<char> = name.chars().collect();
    let mut text = String::new();
    for (at, character) in characters.iter().enumerate() {
        if character.is_uppercase() && at > 0 {
            let after_lower = !characters[at - 1].is_uppercase() && characters[at - 1] != '_';
            let before_lower = characters.get(at + 1).is_some_and(|next| next.is_lowercase());
            if after_lower || (characters[at - 1].is_uppercase() && before_lower) {
                text.push('_');
            }
        }
        text.extend(character.to_lowercase());
    }
    text
}

fn command_parts(
    function: &ItemFn,
    signature: &Signature,
    input_type: &Type,
    output_type: &Type,
    turn_value: &TokenStream,
    dated: Option<&TokenStream>,
) -> TokenStream {
    let handle = &function.sig.ident;
    let description = description(function);
    let visibility = &function.vis;
    let (decode, argument, parameter) = if signature.input.is_some() {
        (
            quote!(let input: #input_type = ::downbeat::__private::decode_value(&input)?;),
            quote!(input),
            quote!(input: #input_type),
        )
    } else {
        (quote!(let _ = input;), quote!(), quote!())
    };
    let (test_date, run_date, date_argument) = if signature.dated {
        (
            quote!(let __date = ::downbeat::__private::test_date(run);),
            quote!(let __date = ::downbeat::__private::command_date(__date)?;),
            quote!(__date,),
        )
    } else {
        (quote!(let _ = run;), quote!(let _ = __date;), quote!())
    };
    let test_documentation = if signature.dated {
        "The program this command would start for an input on the date of `run`, for a test. Give \
         the run its date with `TestRun::new().for_date(…)`; without one this panics."
    } else {
        "The program this command would start for an input, for a test."
    };
    quote! {
        impl #handle {
            #[doc = #test_documentation]
            #visibility fn test(self, run: &::downbeat::testing::TestRun, #parameter) -> ::downbeat::ProgramSpec {
                #test_date
                ::downbeat::__private::program_spec(Self::call(#date_argument #argument))
            }

            fn __program(
                input: ::downbeat::__private::Value,
                __date: ::core::option::Option<::downbeat::__private::NaiveDate>,
            ) -> ::core::result::Result<::downbeat::ProgramSpec, ::std::string::String> {
                #run_date
                #decode
                let program: ::downbeat::Program<#output_type> = Self::call(#date_argument #argument);
                ::core::result::Result::Ok(::downbeat::__private::program_spec(program))
            }

            fn __spec() -> ::downbeat::__private::JobSpec {
                ::downbeat::__private::JobSpec::command::<Self>(#description, Self::__policy(), #turn_value, Self::__program)
                #dated
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_parameter_is_named_after_its_dependency_type() {
        let types: Vec<Type> = vec![
            syn::parse_quote!(Exchange),
            syn::parse_quote!(crate::HttpClient),
            syn::parse_quote!(Pool),
            syn::parse_quote!(Pool),
            syn::parse_quote!([u8]),
            syn::parse_quote!(Input),
            syn::parse_quote!(Type),
        ];
        let names: Vec<String> = test_parameter_names(&types).iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            ["exchange", "http_client", "pool", "dependency_3", "dependency_4", "dependency_5", "dependency_6"],
            "a repeated type, a type without a name, and a name taken or reserved fall back to the position"
        );
    }
}
