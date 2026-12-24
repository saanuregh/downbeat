//! `#[derive(TaskData)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields};

use crate::data_field_kind::{
    any_field_kind, can_inspect_field, delegated_field_kind, enum_field_kind, probe_field_meta, unnamed_field_kind,
};
use crate::data_identity::{enum_identity, is_phantom_data, single_field_identity, unnamed_struct_identity};
use crate::serde_attrs::{SerdeOptions, renamed, serde_options};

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

    let mut shapes = Vec::new();
    let mut identity = None;
    let mut field_kind_methods = None;
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => {
                let found = named_fields(named, &container, converted, &generic_params)?;
                shapes = found.shapes;
                identity = found.identity;
                field_kind_methods = found.field_kind_methods;
            }
            Fields::Unnamed(unnamed) => {
                for field in &unnamed.unnamed {
                    reject_task_data_attrs(&field.attrs)?;
                }
                identity = unnamed_struct_identity(unnamed, &container);
                if !converted {
                    field_kind_methods = unnamed_field_kind(unnamed, &container, &generic_params);
                }
            }
            Fields::Unit => {
                if !converted {
                    field_kind_methods = Some(any_field_kind());
                }
            }
        },
        Data::Enum(data) => {
            for variant in &data.variants {
                reject_task_data_attrs(&variant.attrs)?;
                for field in &variant.fields {
                    reject_task_data_attrs(&field.attrs)?;
                }
            }
            identity = enum_identity(data, &container);
            if !converted {
                field_kind_methods = Some(enum_field_kind(data, &container));
            }
        }
        Data::Union(data) => {
            for field in &data.fields.named {
                reject_task_data_attrs(&field.attrs)?;
            }
            if !converted {
                field_kind_methods = Some(any_field_kind());
            }
        }
    }

    let shape_body = if shapes.is_empty() {
        quote!(::downbeat::Shape::with_fields(#type_name, ::std::vec::Vec::new()))
    } else {
        quote! {
            #[allow(unused_mut)]
            let mut __shapes = ::std::vec::Vec::new();
            #(#shapes)*
            ::downbeat::Shape::with_fields(#type_name, __shapes)
        }
    };

    let field_kind_impl = field_kind_methods.map(|methods| {
        quote! {
            impl #impl_generics ::downbeat::__private::FieldKind for #name #type_generics #where_clause {
                #methods
            }
        }
    });

    Ok(quote! {
        impl #impl_generics ::downbeat::TaskData for #name #type_generics #where_clause {
            #identity
            fn shape() -> ::downbeat::Shape {
                #shape_body
            }
        }
        #field_kind_impl
    })
}

/// What a struct's named fields give its `TaskData`: statements building each field's shape, an
/// optional `fn identity(&self)` override, and an optional `impl FieldKind` method set.
struct Named {
    shapes: Vec<TokenStream>,
    identity: Option<TokenStream>,
    field_kind_methods: Option<TokenStream>,
}

pub(crate) fn cfg_attrs(attrs: &[syn::Attribute]) -> Vec<&syn::Attribute> {
    attrs.iter().filter(|attribute| attribute.path().is_ident("cfg")).collect()
}

struct WrittenField<'a> {
    ident: &'a syn::Ident,
    ty: &'a syn::Type,
    compared: bool,
    cfgs: Vec<&'a syn::Attribute>,
    can_delegate: bool,
    can_inspect: bool,
}

fn named_fields(
    named: &syn::FieldsNamed,
    container: &SerdeOptions,
    converted: bool,
    generic_params: &[&syn::Ident],
) -> syn::Result<Named> {
    let mut shapes = Vec::new();
    let mut not_compared = Vec::new();
    let mut nested = Vec::new();
    let mut written_fields = Vec::new();
    // Serde writes such a struct as another value, so its fields' places are unknown.
    let transparent = container.has_any(&["transparent"]) && !container.has_any(&["into"]);
    let written_another_way = container.has_any(&["into", "transparent"]);
    let container_default = container.has_any(&["default"]);

    for field in &named.named {
        let ident = field.ident.as_ref().expect("named field");
        let cfgs = cfg_attrs(&field.attrs);
        let options = serde_options(&field.attrs);
        if let Some(flatten) = options.flatten {
            return Err(syn::Error::new(
                flatten,
                "TaskData cannot describe a flattened field; write its fields in this struct",
            ));
        }
        let rust_name = ident.to_string().trim_start_matches("r#").to_owned();
        let name = |own: &Option<String>, rule: &Option<String>| {
            own.clone()
                .unwrap_or_else(|| rule.as_deref().map_or_else(|| rust_name.clone(), |rule| renamed(rule, &rust_name)))
        };
        let written = name(&options.rename.serialize, &container.rename_all.serialize);
        let read = name(&options.rename.deserialize, &container.rename_all.deserialize);
        let compared = !has_not_compared(field)?;
        let ty = &field.ty;
        let skipped_on_write = options.has_any(&["skip", "skip_serializing"]);
        let written_by_serde = !skipped_on_write && !options.has_any(&["with", "serialize_with"]);
        let can_inspect = can_inspect_field(ty, &options, converted, generic_params);
        if !skipped_on_write && !is_phantom_data(ty) {
            let can_delegate = written_by_serde && !options.has_any(&["skip_serializing_if"]);
            written_fields.push(WrittenField { ident, ty, compared, cfgs: cfgs.clone(), can_delegate, can_inspect });
        }
        // A field serde never writes is in no identity, so there is nothing to leave out.
        if !written_another_way {
            if !compared && !skipped_on_write {
                not_compared.push(quote! {
                    #(#cfgs)*
                    __not_compared.push(#written);
                });
            } else if compared && written_by_serde {
                nested.push(quote! {
                    #(#cfgs)*
                    __nested.push((#written, (&::downbeat::__private::FieldIdentity(&self.#ident)).nested_identity()));
                });
            }
        }
        // A field serde never reads cannot be sent, so a form must not offer it.
        if options.has_any(&["skip", "skip_deserializing"]) {
            continue;
        }
        let not_written = written_another_way || skipped_on_write;
        shapes.push(field_shape_push(&FieldMeta {
            field,
            cfgs: &cfgs,
            options: &options,
            read: &read,
            written: &written,
            compared,
            can_inspect,
            has_default: container_default || options.has_any(&["default"]),
            not_written,
        }));
    }

    let field_kind_methods = if converted {
        None
    } else if transparent {
        match written_fields.as_slice() {
            [WrittenField { ty, cfgs, can_inspect: true, .. }] => Some(delegated_field_kind(ty, cfgs, true)),
            // An uninspectable transparent field (generic or custom serde) omits `FieldKind` so
            // `FieldProbe` can fall back to `SerdeFieldProbe`.
            _ => None,
        }
    } else {
        Some(any_field_kind())
    };
    let identity = named_identity(transparent, &written_fields, &not_compared, &nested);
    Ok(Named { shapes, identity, field_kind_methods })
}

fn named_identity(
    transparent: bool,
    written_fields: &[WrittenField<'_>],
    not_compared: &[TokenStream],
    nested: &[TokenStream],
) -> Option<TokenStream> {
    if transparent {
        // Serde writes a transparent struct as its single written field directly.
        return match written_fields {
            [WrittenField { compared: false, cfgs, .. }] => Some(quote! {
                fn identity(&self) -> ::downbeat::__private::Value {
                    #(#cfgs)*
                    {
                        return ::downbeat::__private::Value::Null;
                    }
                    #[allow(unreachable_code)]
                    ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null)
                }
            }),
            [WrittenField { ident, compared: true, cfgs, can_delegate: true, .. }] => {
                Some(single_field_identity(&quote!(&self.#ident), cfgs))
            }
            _ => None,
        };
    }
    (!not_compared.is_empty() || !nested.is_empty()).then(|| {
        quote! {
            fn identity(&self) -> ::downbeat::__private::Value {
                #[allow(unused_imports)]
                use ::downbeat::__private::{NestedIdentity as _, PlainIdentity as _};
                let __value = ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null);
                #[allow(unused_mut)]
                let mut __not_compared: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
                #(#not_compared)*
                #[allow(unused_mut)]
                let mut __nested: ::std::vec::Vec<(&'static str, ::core::option::Option<::downbeat::__private::Value>)> =
                    ::std::vec::Vec::new();
                #(#nested)*
                ::downbeat::__private::compared_identity(__value, &__not_compared, __nested)
            }
        }
    })
}

#[expect(clippy::struct_excessive_bools, reason = "independent facts about one struct field")]
struct FieldMeta<'a> {
    field: &'a syn::Field,
    cfgs: &'a [&'a syn::Attribute],
    options: &'a SerdeOptions,
    read: &'a str,
    written: &'a str,
    compared: bool,
    can_inspect: bool,
    has_default: bool,
    not_written: bool,
}

fn field_shape_push(meta: &FieldMeta<'_>) -> TokenStream {
    let ty = &meta.field.ty;
    let ty_text = quote!(#ty).to_string().replace(' ', "");
    let description = crate::doc::doc_text(&meta.field.attrs).map_or_else(
        || quote!(::std::option::Option::None),
        |text| quote!(::std::option::Option::Some(::std::string::String::from(#text))),
    );
    let read = meta.read;
    let written = meta.written;
    let compared = meta.compared;
    let has_default = meta.has_default;
    let cfgs = meta.cfgs;
    let read_by_function = meta.options.has_any(&["with", "deserialize_with"]).then(|| quote!(.__read_by_function()));
    let not_written = meta.not_written.then(|| quote!(.__not_written()));
    if meta.can_inspect {
        let probe = probe_field_meta(ty, &quote!(0));
        quote! {
            #(#cfgs)*
            __shapes.push(
                ::downbeat::FieldShape::__from_meta(
                    ::std::string::String::from(#read),
                    ::std::string::String::from(#written),
                    #ty_text,
                    #probe,
                    #compared,
                    #description,
                    #has_default,
                )#read_by_function #not_written
            );
        }
    } else {
        quote! {
            #(#cfgs)*
            __shapes.push(
                ::downbeat::FieldShape::__uninspected(
                    ::std::string::String::from(#read),
                    ::std::string::String::from(#written),
                    ::std::string::String::from(#ty_text),
                    #compared,
                    #description,
                    #has_default,
                )#read_by_function #not_written
            );
        }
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
pub(crate) fn mentions_any(ty: &syn::Type, generic_params: &[&syn::Ident]) -> bool {
    !generic_params.is_empty()
        && walk_type_tokens(quote!(#ty), &|ident, is_lifetime| !is_lifetime && generic_params.contains(&ident))
}

/// Whether the type names any lifetime other than `'static`.
pub(crate) fn mentions_non_static_lifetime(ty: &syn::Type) -> bool {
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

    use super::{TASK_DATA_PLACE, expand, mentions_any, mentions_non_static_lifetime};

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
    fn cfg_attributes_propagate_to_shapes_not_compared_and_nested() {
        let expanded = expand(quote! {
            struct S {
                #[cfg(feature = "alpha")]
                #[task_data(not_compared)]
                a: ExtraA,
                #[cfg(feature = "beta")]
                b: ExtraB,
            }
        })
        .unwrap()
        .to_string();
        assert!(expanded.contains(r#"# [cfg (feature = "alpha")] __not_compared . push ("a")"#), "{expanded}");
        assert!(expanded.contains(r#"# [cfg (feature = "alpha")] __shapes . push"#), "{expanded}");
        assert!(expanded.contains(r#"# [cfg (feature = "beta")] __nested . push"#), "{expanded}");
        assert!(expanded.contains(r#"# [cfg (feature = "beta")] __shapes . push"#), "{expanded}");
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
