//! `#[derive(JobData)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields};

pub(crate) fn expand(item: TokenStream) -> syn::Result<TokenStream> {
    let input: DeriveInput = syn::parse2(item)?;
    let name = &input.ident;
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    let type_name = name.to_string();

    let generic_types: Vec<&syn::Ident> = input.generics.type_params().map(|param| &param.ident).collect();
    // Converted through another type, the struct's fields need not implement serde.
    let converted = serde_options(&input.attrs).has_any(&["from", "try_from", "into"]);
    let mut fields = Vec::new();
    let mut not_compared = Vec::new();
    if let Data::Struct(data) = &input.data
        && let Fields::Named(named) = &data.fields
    {
        for field in &named.named {
            let ident = field.ident.as_ref().expect("named field");
            let options = serde_options(&field.attrs);
            let serialized =
                options.rename.clone().unwrap_or_else(|| ident.to_string().trim_start_matches("r#").to_owned());
            let compared = !has_not_compared(field)?;
            if !compared {
                not_compared.push(serialized.clone());
            }
            let ty = &field.ty;
            let ty_text = quote!(#ty).to_string().replace(' ', "");
            // A field serde skips or reads with the product's own function, or of a generic type,
            // may have a type without serde code to read values from.
            let own_way = options.has_any(&[
                "with",
                "deserialize_with",
                "serialize_with",
                "skip",
                "skip_deserializing",
                "skip_serializing",
            ]);
            let choices = if converted || own_way || mentions_any(ty, &generic_types) {
                quote!(::downbeat::__private::Choices::default())
            } else {
                quote!(::downbeat::__private::choices::<#ty>())
            };
            let description = crate::doc::doc_text(&field.attrs).map_or_else(
                || quote!(::std::option::Option::None),
                |text| quote!(::std::option::Option::Some(#text.to_owned())),
            );
            fields.push(quote! {{
                let choices = #choices;
                ::downbeat::FieldShape {
                    name: #serialized.to_owned(),
                    type_name: #ty_text.to_owned(),
                    compared: #compared,
                    values: choices.values,
                    list: choices.list,
                    description: #description,
                }
            }});
        }
    } else if let Some(attribute) = input.attrs.iter().find(|a| a.path().is_ident("job_data")) {
        return Err(syn::Error::new_spanned(attribute, "#[job_data(…)] belongs on a field of a struct"));
    }

    let identity = (!not_compared.is_empty()).then(|| {
        quote! {
            fn identity(&self) -> ::downbeat::__private::Value {
                let value = ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null);
                ::downbeat::__private::without_fields(value, &[#(#not_compared),*])
            }
        }
    });

    Ok(quote! {
        impl #impl_generics ::downbeat::JobData for #name #type_generics #where_clause {
            #identity
            fn shape() -> ::downbeat::Shape {
                ::downbeat::Shape { type_name: #type_name.to_owned(), fields: vec![#(#fields),*] }
            }
        }
    })
}

/// The `#[serde(…)]` options of a field or container: the name of each, and `rename = "…"`.
struct SerdeOptions {
    names: Vec<String>,
    rename: Option<String>,
}

impl SerdeOptions {
    fn has_any(&self, names: &[&str]) -> bool {
        self.names.iter().any(|name| names.contains(&name.as_str()))
    }
}

fn serde_options(attributes: &[syn::Attribute]) -> SerdeOptions {
    let mut options = SerdeOptions { names: Vec::new(), rename: None };
    for attribute in attributes.iter().filter(|a| a.path().is_ident("serde")) {
        // Serde checks its own options; each is read past whatever its form, so one written as a
        // list, such as `rename(deserialize = "…")`, does not hide the ones after it.
        let _ = attribute.parse_nested_meta(|meta| {
            let is_rename = meta.path.is_ident("rename");
            if let Some(name) = meta.path.get_ident() {
                options.names.push(name.to_string());
            }
            if meta.input.peek(syn::Token![=]) {
                let value: syn::Expr = meta.value()?.parse()?;
                if is_rename && let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) = value {
                    options.rename = Some(text.value());
                }
            } else if meta.input.peek(syn::token::Paren) {
                let content;
                syn::parenthesized!(content in meta.input);
                let _: TokenStream = content.parse()?;
            }
            Ok(())
        });
    }
    options
}

/// Whether the type names one of these generic parameters anywhere in it.
fn mentions_any(ty: &syn::Type, generic_types: &[&syn::Ident]) -> bool {
    fn walk(tokens: TokenStream, generic_types: &[&syn::Ident]) -> bool {
        tokens.into_iter().any(|token| match token {
            proc_macro2::TokenTree::Ident(ident) => generic_types.contains(&&ident),
            proc_macro2::TokenTree::Group(group) => walk(group.stream(), generic_types),
            _ => false,
        })
    }
    !generic_types.is_empty() && walk(quote!(#ty), generic_types)
}

fn has_not_compared(field: &syn::Field) -> syn::Result<bool> {
    let mut found = false;
    for attribute in field.attrs.iter().filter(|a| a.path().is_ident("job_data")) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("not_compared") {
                found = true;
                Ok(())
            } else {
                Err(meta.error("the only option is #[job_data(not_compared)]"))
            }
        })?;
    }
    Ok(found)
}
