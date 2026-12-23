//! `#[derive(TaskData)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned as _;
use syn::{Data, DeriveInput, Fields};

const TASK_DATA_PLACE: &str = "#[task_data(not_compared)] belongs on a named field of a struct";

pub(crate) fn expand(item: TokenStream) -> syn::Result<TokenStream> {
    let input: DeriveInput = syn::parse2(item)?;
    let name = &input.ident;
    let mut generics = input.generics.clone();
    if !generics.params.is_empty() {
        generics.make_where_clause().predicates.push(syn::parse_quote!(
            Self: ::downbeat::__private::Serialize
                + ::downbeat::__private::DeserializeOwned
                + ::core::marker::Send
                + ::core::marker::Sync
                + 'static
        ));
    }
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let type_name = name.to_string();

    let generic_params: Vec<&syn::Ident> = input
        .generics
        .type_params()
        .map(|param| &param.ident)
        .chain(input.generics.const_params().map(|param| &param.ident))
        .collect();
    let container = serde_options(&input.attrs);
    // Converted through another type, the struct's fields need not implement serde.
    let converted = container.has_any(&["from", "try_from", "into"]);
    reject_task_data_attrs(&input.attrs)?;

    let mut fields = Named::default();
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => {
                fields = named_fields(named, &container, converted, &generic_params)?;
            }
            Fields::Unnamed(unnamed) => {
                for field in &unnamed.unnamed {
                    reject_task_data_attrs(&field.attrs)?;
                }
            }
            Fields::Unit => {}
        },
        Data::Enum(data) => {
            for variant in &data.variants {
                reject_task_data_attrs(&variant.attrs)?;
                for field in &variant.fields {
                    reject_task_data_attrs(&field.attrs)?;
                }
            }
        }
        Data::Union(data) => {
            for field in &data.fields.named {
                reject_task_data_attrs(&field.attrs)?;
            }
        }
    }

    let Named { shapes, not_compared, nested } = fields;
    let identity = (!not_compared.is_empty() || !nested.is_empty()).then(|| {
        quote! {
            fn identity(&self) -> ::downbeat::__private::Value {
                #[allow(unused_imports)]
                use ::downbeat::__private::{NestedIdentity as _, PlainIdentity as _};
                let __value = ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null);
                #[allow(unused_mut)]
                let mut __nested = ::std::vec::Vec::new();
                #(#nested)*
                ::downbeat::__private::compared_identity(__value, &[#(#not_compared),*], __nested)
            }
        }
    });

    Ok(quote! {
        impl #impl_generics ::downbeat::TaskData for #name #type_generics #where_clause {
            #identity
            fn shape() -> ::downbeat::Shape {
                ::downbeat::Shape::with_fields(#type_name, ::std::vec![#(#shapes),*])
            }
        }
    })
}

/// What a struct's named fields give its `TaskData`: each field's shape, the names serde writes of
/// the fields left out of its identity, and a statement per field that may have an identity of its
/// own, which replaces its serialized value.
#[derive(Default)]
struct Named {
    shapes: Vec<TokenStream>,
    not_compared: Vec<String>,
    nested: Vec<TokenStream>,
}

fn named_fields(
    named: &syn::FieldsNamed,
    container: &SerdeOptions,
    converted: bool,
    generic_params: &[&syn::Ident],
) -> syn::Result<Named> {
    let mut found = Named::default();
    // Serde writes such a struct as another value, so its fields' places are unknown.
    let written_another_way = container.has_any(&["into", "transparent"]);
    let container_default = container.has_any(&["default"]);
    for field in &named.named {
        let ident = field.ident.as_ref().expect("named field");
        let options = serde_options(&field.attrs);
        if let Some(flatten) = options.flatten {
            return Err(syn::Error::new(
                flatten,
                "TaskData cannot describe a flattened field; write its fields in this struct",
            ));
        }
        let rust_name = ident.to_string().trim_start_matches("r#").to_owned();
        // The names serde writes and reads: the field's own rename, else the struct's rule.
        let name = |own: &Option<String>, rule: &Option<String>| {
            own.clone()
                .unwrap_or_else(|| rule.as_deref().map_or_else(|| rust_name.clone(), |rule| renamed(rule, &rust_name)))
        };
        let written = name(&options.rename.serialize, &container.rename_all.serialize);
        let read = name(&options.rename.deserialize, &container.rename_all.deserialize);
        let compared = !has_not_compared(field)?;
        let ty = &field.ty;
        // A generic or non-'static type cannot be asked whether it implements `TaskData`, so it is
        // compared whole.
        let plain_type = mentions_any(ty, generic_params) || mentions_non_static_lifetime(ty);
        let written_by_serde = !options.has_any(&["skip", "skip_serializing", "with", "serialize_with"]);
        // A field serde never writes is in no identity, so there is nothing to leave out.
        if !compared && !options.has_any(&["skip", "skip_serializing"]) {
            found.not_compared.push(written.clone());
        } else if compared && written_by_serde && !written_another_way && !plain_type {
            let conditions = field.attrs.iter().filter(|attribute| attribute.path().is_ident("cfg"));
            found.nested.push(quote! {
                #(#conditions)*
                __nested.push((#written, (&::downbeat::__private::FieldIdentity(&self.#ident)).nested_identity()));
            });
        }
        // A field serde never reads cannot be sent, so a form must not offer it.
        if options.has_any(&["skip", "skip_deserializing"]) {
            continue;
        }
        let ty_text = quote!(#ty).to_string().replace(' ', "");
        // A field serde skips or reads with the product's own function, or of a generic
        // or non-'static type, may have a type without serde code to read values from.
        let own_way = options.has_any(&[
            "with",
            "deserialize_with",
            "serialize_with",
            "skip",
            "skip_deserializing",
            "skip_serializing",
        ]);
        let can_inspect = !(converted || own_way || plain_type);
        let choices = if can_inspect {
            quote!(::downbeat::__private::choices::<#ty>())
        } else {
            quote!(::downbeat::__private::Choices::default())
        };
        let type_name = if can_inspect {
            quote!(::downbeat::__private::field_type_name::<#ty>(#ty_text))
        } else {
            quote!(::std::string::String::from(#ty_text))
        };
        let description = crate::doc::doc_text(&field.attrs).map_or_else(
            || quote!(::std::option::Option::None),
            |text| quote!(::std::option::Option::Some(::std::string::String::from(#text))),
        );
        let has_default = container_default || options.has_any(&["default"]);
        let read_by_function = options.has_any(&["with", "deserialize_with"]).then(|| quote!(.__read_by_function()));
        found.shapes.push(quote! {{
            let __choices = #choices;
            ::downbeat::FieldShape::__new(
                ::std::string::String::from(#read),
                ::std::string::String::from(#written),
                #type_name,
                #compared,
                __choices.values,
                __choices.list,
                #description,
                #has_default,
            )#read_by_function
        }});
    }
    Ok(found)
}

/// A name serde gives one way when written and maybe another when read.
#[derive(Default)]
struct BothWays {
    serialize: Option<String>,
    deserialize: Option<String>,
}

/// The `#[serde(…)]` options of a field or container: the name of each, `rename` and `rename_all`
/// either way, and where `flatten` is written.
struct SerdeOptions {
    names: Vec<String>,
    rename: BothWays,
    rename_all: BothWays,
    flatten: Option<proc_macro2::Span>,
}

impl SerdeOptions {
    fn has_any(&self, names: &[&str]) -> bool {
        self.names.iter().any(|name| names.contains(&name.as_str()))
    }
}

fn serde_options(attributes: &[syn::Attribute]) -> SerdeOptions {
    let mut options =
        SerdeOptions { names: Vec::new(), rename: BothWays::default(), rename_all: BothWays::default(), flatten: None };
    for attribute in attributes.iter().filter(|a| a.path().is_ident("serde")) {
        // Serde checks its own options; each is read past whatever its form, so one written as a
        // list, such as `rename(deserialize = "…")`, does not hide the ones after it.
        let _ = attribute.parse_nested_meta(|meta| {
            let Some(name) = meta.path.get_ident().map(ToString::to_string) else { return Ok(()) };
            if name == "flatten" {
                options.flatten = Some(meta.path.span());
            }
            let both = match name.as_str() {
                "rename" => Some(&mut options.rename),
                "rename_all" => Some(&mut options.rename_all),
                _ => None,
            };
            options.names.push(name);
            if meta.input.peek(syn::Token![=]) {
                let value: syn::Expr = meta.value()?.parse()?;
                if let (Some(both), syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. })) = (both, value) {
                    both.serialize = Some(text.value());
                    both.deserialize = Some(text.value());
                }
            } else if meta.input.peek(syn::token::Paren) {
                // `rename(serialize = "…", deserialize = "…")`, either one or both.
                if let Some(both) = both {
                    meta.parse_nested_meta(|way| {
                        let text: syn::LitStr = way.value()?.parse()?;
                        if way.path.is_ident("serialize") {
                            both.serialize = Some(text.value());
                        } else if way.path.is_ident("deserialize") {
                            both.deserialize = Some(text.value());
                        }
                        Ok(())
                    })?;
                } else {
                    let content;
                    syn::parenthesized!(content in meta.input);
                    let _: TokenStream = content.parse()?;
                }
            }
            Ok(())
        });
    }
    options
}

/// A field's name under a container's `rename_all` rule, as serde applies it; an unknown rule,
/// which serde refuses by itself, leaves the name as it is.
fn renamed(rule: &str, field: &str) -> String {
    let pascal = || {
        let mut pascal = String::new();
        let mut capitalize = true;
        for ch in field.chars() {
            if ch == '_' {
                capitalize = true;
            } else if capitalize {
                pascal.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                pascal.push(ch);
            }
        }
        pascal
    };
    match rule {
        "UPPERCASE" | "SCREAMING_SNAKE_CASE" => field.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let pascal = pascal();
            let mut chars = pascal.chars();
            chars.next().map_or_default(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
        }
        "kebab-case" => field.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => field.to_ascii_uppercase().replace('_', "-"),
        // "lowercase", "snake_case" and any unknown rule.
        _ => field.to_owned(),
    }
}

/// Walks every identifier in a type's token stream, reporting whether each is preceded by `'`
/// (a lifetime) so callers can match type/const params and lifetimes without conflating `'T` and `T`.
fn walk_type_tokens(tokens: TokenStream, predicate: &impl Fn(&syn::Ident, bool) -> bool) -> bool {
    let mut iter = tokens.into_iter().peekable();
    while let Some(token) = iter.next() {
        match token {
            proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '\'' => {
                if let Some(proc_macro2::TokenTree::Ident(ident)) = iter.peek() {
                    if predicate(ident, true) {
                        return true;
                    }
                    iter.next();
                }
            }
            proc_macro2::TokenTree::Ident(ident) if predicate(&ident, false) => return true,
            proc_macro2::TokenTree::Group(group) if walk_type_tokens(group.stream(), predicate) => return true,
            _ => {}
        }
    }
    false
}

/// Whether the type names one of these generic type or const parameters anywhere in it.
fn mentions_any(ty: &syn::Type, generic_params: &[&syn::Ident]) -> bool {
    !generic_params.is_empty()
        && walk_type_tokens(quote!(#ty), &|ident, is_lifetime| !is_lifetime && generic_params.contains(&ident))
}

/// Whether the type names any lifetime other than `'static`.
fn mentions_non_static_lifetime(ty: &syn::Type) -> bool {
    walk_type_tokens(quote!(#ty), &|ident, is_lifetime| is_lifetime && ident != "static")
}

fn reject_task_data_attrs(attrs: &[syn::Attribute]) -> syn::Result<()> {
    if let Some(attribute) = attrs.iter().find(|a| a.path().is_ident("task_data")) {
        return Err(syn::Error::new_spanned(attribute, TASK_DATA_PLACE));
    }
    Ok(())
}

fn has_not_compared(field: &syn::Field) -> syn::Result<bool> {
    let mut found = false;
    for attribute in field.attrs.iter().filter(|a| a.path().is_ident("task_data")) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("not_compared") {
                found = true;
                Ok(())
            } else {
                Err(meta.error("the only option is #[task_data(not_compared)]"))
            }
        })?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::{TASK_DATA_PLACE, expand, mentions_any, mentions_non_static_lifetime, renamed};

    #[test]
    fn each_rename_all_rule_names_a_field_as_serde_does() {
        let cases = [
            ("lowercase", "request_id"),
            ("UPPERCASE", "REQUEST_ID"),
            ("PascalCase", "RequestId"),
            ("camelCase", "requestId"),
            ("snake_case", "request_id"),
            ("SCREAMING_SNAKE_CASE", "REQUEST_ID"),
            ("kebab-case", "request-id"),
            ("SCREAMING-KEBAB-CASE", "REQUEST-ID"),
        ];
        for (rule, expected) in cases {
            assert_eq!(renamed(rule, "request_id"), expected, "{rule}");
        }
        assert_eq!(renamed("camelCase", "id"), "id");
    }

    #[test]
    fn mentions_any_finds_type_and_const_params_without_matching_lifetimes() {
        let t: syn::Ident = syn::parse_quote!(T);
        let n: syn::Ident = syn::parse_quote!(N);
        let params = [&t, &n];
        assert!(mentions_any(&syn::parse_quote!(Option<T>), &params));
        assert!(mentions_any(&syn::parse_quote!([u8; N]), &params));
        assert!(!mentions_any(&syn::parse_quote!(&'T str), &params));
        assert!(!mentions_any(&syn::parse_quote!(Venue), &params));
    }

    #[test]
    fn mentions_non_static_lifetime_ignores_static_and_path_segments() {
        assert!(mentions_non_static_lifetime(&syn::parse_quote!(&'a str)));
        assert!(mentions_non_static_lifetime(&syn::parse_quote!(std::borrow::Cow<'a, str>)));
        assert!(mentions_non_static_lifetime(&syn::parse_quote!(&'_ str)));
        assert!(!mentions_non_static_lifetime(&syn::parse_quote!(&'static str)));
        assert!(!mentions_non_static_lifetime(&syn::parse_quote!(a::Venue)));
    }

    #[test]
    fn rejects_task_data_attribute_outside_named_struct_fields() {
        let cases = [
            quote!(
                #[task_data(not_compared)]
                struct S {
                    x: u32,
                }
            ),
            quote!(
                #[task_data(not_compared)]
                struct Unit;
            ),
            quote!(
                struct Tuple(#[task_data(not_compared)] u32);
            ),
            quote!(
                enum E {
                    #[task_data(not_compared)]
                    A,
                }
            ),
            quote!(
                enum E {
                    A {
                        #[task_data(not_compared)]
                        x: u32,
                    },
                }
            ),
            quote!(
                enum E {
                    A(#[task_data(not_compared)] u32),
                }
            ),
            quote!(union U { #[task_data(not_compared)] x: u32 }),
        ];
        for case in cases {
            let err = expand(case.clone()).expect_err(&format!("expected error for {case}"));
            assert_eq!(err.to_string(), TASK_DATA_PLACE, "for {case}");
        }
    }
}
