//! `#[program]`: a function that returns a `downbeat::Program` becomes a task done by that program.
//! It shares the handle and registration with `#[task]` ([`crate::task`]); this module has
//! the program's own signature and generated parts.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemFn, PathArguments, ReturnType, Type};

use crate::task::{Places, Signature, description, input_and_state, is_by_value};

/// Where a dated program's `date: ForDate` and a program's `dry_run: DryRun` go, said wherever
/// another place is used.
const PROGRAM_PLACES: Places = Places {
    run: "a #[program] takes no `run: Run`: the worker starts its program and watches it",
    date: "a dated #[program] takes `date: ForDate` first, by value, then its input",
    dry_run: "a #[program] takes `dry_run: DryRun` after its date and before its input, by value",
};

/// `fn name(date: ForDate, dry_run: DryRun, input: In) -> Program`, with the date, the dry-run flag
/// and the input optional. A program reports only its exit status, so the task's output is `()`.
pub(crate) fn program_signature(function: &ItemFn) -> syn::Result<Signature> {
    if function.sig.asyncness.is_some() {
        return Err(syn::Error::new_spanned(
            function.sig.asyncness,
            "a #[program] function only describes the program, so it is not async",
        ));
    }
    let mut parameters = function.sig.inputs.iter().peekable();
    let dated = parameters.next_if(|parameter| is_by_value(parameter, "ForDate")).is_some();
    let dry_run = parameters.next_if(|parameter| is_by_value(parameter, "DryRun")).is_some();
    let (input, state) = input_and_state(parameters, &PROGRAM_PLACES)?;
    if let Some(state) = &state {
        return Err(syn::Error::new_spanned(
            state,
            "a #[program] function takes only its input; the program gets what it needs from its environment",
        ));
    }
    returns_program(&function.sig.output)?;
    Ok(Signature { takes_run: false, dated, dry_run, input, state, output: syn::parse_quote!(()) })
}

/// Refuses a return type other than `Program`.
fn returns_program(output: &ReturnType) -> syn::Result<()> {
    let message = "a #[program] function must return `Program`";
    let ReturnType::Type(_, ty) = output else {
        return Err(syn::Error::new_spanned(output, message));
    };
    let is_program = match &**ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Program" && matches!(segment.arguments, PathArguments::None)),
        _ => false,
    };
    if is_program { Ok(()) } else { Err(syn::Error::new_spanned(ty, message)) }
}

pub(crate) fn program_parts(function: &ItemFn, signature: &Signature, input_type: &Type) -> TokenStream {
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
            quote!(let __date = ::downbeat::__private::program_date(__date)?;),
            quote!(__date,),
        )
    } else {
        (quote!(let _ = run;), quote!(let _ = __date;), quote!())
    };
    let (test_dry_run, run_dry_run, dry_run_argument, dry_run_fact) = if signature.dry_run {
        (
            quote!(let __dry_run = ::downbeat::__private::test_dry_run(run);),
            quote!(let __dry_run = ::downbeat::DryRun::from(__dry_run);),
            quote!(__dry_run,),
            quote!(.supports_dry_run()),
        )
    } else {
        (quote!(), quote!(let _ = __dry_run;), quote!(), quote!())
    };
    let (test_input_value, test_input_parameter) =
        if signature.input.is_some() { (quote!(&input), quote!(input)) } else { (quote!(&()), quote!(_)) };
    let test_documentation = if signature.dated {
        "The program this task would start for an input on the date of `run`, for a test, or how \
         the run would fail before starting it, as in production: an input goes through JSON, and \
         a value that looks like an option is refused. Make `run` with `TestRun::dated(task, date)`."
    } else {
        "The program this task would start for an input, for a test, or how the run would fail \
         before starting it, as in production: an input goes through JSON, and a value that looks \
         like an option is refused."
    };
    quote! {
        impl #handle {
            #[doc = #test_documentation]
            #visibility fn test<__S>(
                self,
                run: &::downbeat::testing::TestRun<Self, __S>,
                #parameter
            ) -> ::downbeat::Outcome<::downbeat::ProgramSpec> {
                #test_date
                #test_dry_run
                ::downbeat::__private::test_program(#test_input_value, |#test_input_parameter| {
                    Self::call(#date_argument #dry_run_argument #argument)
                })
            }

            fn __program(
                input: ::downbeat::__private::Value,
                __date: ::core::option::Option<::downbeat::__private::NaiveDate>,
                __dry_run: bool,
            ) -> ::core::result::Result<::downbeat::ProgramSpec, ::std::string::String> {
                #run_date
                #run_dry_run
                #decode
                let program: ::downbeat::Program = Self::call(#date_argument #dry_run_argument #argument);
                ::core::result::Result::Ok(::downbeat::__private::program_spec(program))
            }

            fn __spec() -> ::downbeat::__private::TaskSpec {
                ::downbeat::__private::TaskSpec::program::<Self>(#description, Self::__program)
                #dry_run_fact
            }
        }
    }
}
