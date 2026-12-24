//! `TaskData::identity` generation for single-field transparent structs, tuple structs, and enums
//! across externally, internally, adjacently, and untagged serde representations.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Fields;

use crate::data::cfg_attrs;
use crate::serde_attrs::{SerdeOptions, renamed, renamed_variant, serde_options};

pub(crate) fn single_field_identity(access: &TokenStream, cfgs: &[&syn::Attribute]) -> TokenStream {
    quote! {
        fn identity(&self) -> ::downbeat::__private::Value {
            #[allow(unused_imports)]
            use ::downbeat::__private::{NestedIdentity as _, PlainIdentity as _};
            #[allow(unused_mut)]
            let mut __found: ::core::option::Option<::downbeat::__private::Value> = ::core::option::Option::None;
            #(#cfgs)*
            {
                __found = (&::downbeat::__private::FieldIdentity(#access)).nested_identity();
            }
            __found.unwrap_or_else(|| ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null))
        }
    }
}

/// `fn identity(&self)` for a tuple struct so nested `#[task_data(not_compared)]` fields inside its
/// elements are stripped.
pub(crate) fn unnamed_struct_identity(unnamed: &syn::FieldsUnnamed, container: &SerdeOptions) -> Option<TokenStream> {
    if container.has_any(&["into"]) {
        return None;
    }
    let transparent = container.has_any(&["transparent"]);
    let fields: Vec<_> = unnamed
        .unnamed
        .iter()
        .enumerate()
        .map(|(index, field)| {
            (syn::Index::from(index), cfg_attrs(&field.attrs), serde_options(&field.attrs), is_phantom_data(&field.ty))
        })
        .collect();

    if fields.len() == 1 {
        let (idx, cfgs, options, _) = &fields[0];
        if options.has_any(&["skip", "skip_serializing", "with", "serialize_with", "skip_serializing_if"]) {
            return None;
        }
        return Some(single_field_identity(&quote!(&self.#idx), cfgs));
    }
    if transparent {
        let written: Vec<_> = fields
            .iter()
            .filter(|(_, _, opts, phantom)| !phantom && !opts.has_any(&["skip", "skip_serializing"]))
            .collect();
        return match written.as_slice() {
            [(idx, cfgs, opts, _)] if !opts.has_any(&["with", "serialize_with", "skip_serializing_if"]) => {
                Some(single_field_identity(&quote!(&self.#idx), cfgs))
            }
            _ => None,
        };
    }
    if fields.iter().any(|(_, _, opts, _)| opts.has_any(&["skip_serializing_if"])) {
        return None;
    }
    let mut patches = Vec::new();
    let mut has_nested = false;
    for (idx, cfgs, opts, _) in &fields {
        if opts.has_any(&["skip", "skip_serializing"]) {
            continue;
        }
        let custom = opts.has_any(&["with", "serialize_with"]);
        has_nested |= !custom;
        patches.push(tuple_slot_patch(&quote!(&self.#idx), cfgs, custom));
    }
    has_nested.then(|| {
        quote! {
            fn identity(&self) -> ::downbeat::__private::Value {
                #[allow(unused_imports)]
                use ::downbeat::__private::{NestedIdentity as _, PlainIdentity as _};
                let mut __value = ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null);
                if let ::downbeat::__private::Value::Array(ref mut __items) = __value {
                    #[allow(unused_mut, unused_assignments)]
                    let mut __index: usize = 0;
                    #(#patches)*
                }
                __value
            }
        }
    })
}

/// `fn identity(&self)` for an enum across externally, internally, adjacently, and untagged serde
/// representations so nested `#[task_data(not_compared)]` fields inside variants are stripped.
pub(crate) fn enum_identity(data: &syn::DataEnum, container: &SerdeOptions) -> Option<TokenStream> {
    if container.has_any(&["into"]) {
        return None;
    }
    let tagging = EnumTagging {
        untagged: container.has_any(&["untagged"]),
        tag: container.tag.as_deref(),
        content: container.content.as_deref(),
    };

    let mut arms = Vec::new();
    for variant in &data.variants {
        let v_cfgs = cfg_attrs(&variant.attrs);
        let v_opts = serde_options(&variant.attrs);
        if v_opts.has_any(&["skip", "skip_serializing", "with", "serialize_with"]) {
            continue;
        }
        let variant_tagging = if v_opts.has_any(&["untagged"]) {
            EnumTagging { untagged: true, tag: None, content: None }
        } else {
            tagging
        };
        let v_ident = &variant.ident;
        let rust_variant = v_ident.to_string().trim_start_matches("r#").to_owned();
        let v_written = v_opts.rename.serialize.clone().unwrap_or_else(|| {
            container
                .rename_all
                .serialize
                .as_deref()
                .map_or_else(|| rust_variant.clone(), |rule| renamed_variant(rule, &rust_variant))
        });

        let arm = match &variant.fields {
            Fields::Unit => None,
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                enum_newtype_arm(v_ident, &v_written, &v_cfgs, &unnamed.unnamed[0], variant_tagging)
            }
            Fields::Unnamed(unnamed) => enum_tuple_arm(v_ident, &v_written, &v_cfgs, unnamed, variant_tagging),
            Fields::Named(named) => {
                let fields_rule =
                    v_opts.rename_all.serialize.as_deref().or(container.rename_all_fields.serialize.as_deref());
                enum_named_arm(v_ident, &v_written, &v_cfgs, named, fields_rule, variant_tagging)
            }
        };
        if let Some(arm) = arm {
            arms.push(arm);
        }
    }

    (!arms.is_empty()).then(|| {
        quote! {
            fn identity(&self) -> ::downbeat::__private::Value {
                #[allow(unused_imports)]
                use ::downbeat::__private::{NestedIdentity as _, PlainIdentity as _};
                let mut __value = ::downbeat::__private::to_value(self).unwrap_or(::downbeat::__private::Value::Null);
                match self {
                    #(#arms)*
                    #[allow(unreachable_patterns)]
                    _ => {}
                }
                __value
            }
        }
    })
}

#[derive(Clone, Copy)]
struct EnumTagging<'a> {
    untagged: bool,
    tag: Option<&'a str>,
    content: Option<&'a str>,
}

impl EnumTagging<'_> {
    fn is_internally_tagged(self) -> bool {
        !self.untagged && self.tag.is_some() && self.content.is_none()
    }

    fn payload(self, v_written: &str) -> TokenStream {
        if self.untagged || self.is_internally_tagged() {
            quote!(::core::option::Option::Some(&mut __value))
        } else if let Some(content) = self.content {
            quote!(__value.get_mut(#content))
        } else {
            quote!(__value.get_mut(#v_written))
        }
    }
}

/// Whether `ty` is `PhantomData<…>` (which `#[serde(transparent)]` treats as zero-sized without
/// requiring `#[serde(skip)]`).
pub(crate) fn is_phantom_data(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else { return false };
    path.qself.is_none() && path.path.segments.last().is_some_and(|segment| segment.ident == "PhantomData")
}

fn tuple_slot_patch(access: &TokenStream, cfgs: &[&syn::Attribute], custom: bool) -> TokenStream {
    if custom {
        quote! {
            #(#cfgs)*
            {
                __index += 1;
            }
        }
    } else {
        quote! {
            #(#cfgs)*
            {
                if let (::core::option::Option::Some(__id), ::core::option::Option::Some(__slot)) = (
                    (&::downbeat::__private::FieldIdentity(#access)).nested_identity(),
                    __items.get_mut(__index),
                ) {
                    *__slot = __id;
                }
                __index += 1;
            }
        }
    }
}

fn enum_newtype_arm(
    v_ident: &syn::Ident,
    v_written: &str,
    v_cfgs: &[&syn::Attribute],
    field: &syn::Field,
    tagging: EnumTagging<'_>,
) -> Option<TokenStream> {
    let f_cfgs = cfg_attrs(&field.attrs);
    let opts = serde_options(&field.attrs);
    if opts.has_any(&["skip", "skip_serializing", "with", "serialize_with", "skip_serializing_if"]) {
        return None;
    }
    let apply = if tagging.untagged {
        quote! {
            if let ::core::option::Option::Some(__id) = __id {
                __value = __id;
            }
        }
    } else if let (Some(_), Some(c)) = (tagging.tag, tagging.content) {
        quote! {
            if let (::core::option::Option::Some(__id), ::core::option::Option::Some(__slot)) =
                (__id, __value.get_mut(#c))
            {
                *__slot = __id;
            }
        }
    } else if let Some(t) = tagging.tag {
        quote! {
            match __id {
                ::core::option::Option::Some(::downbeat::__private::Value::Object(mut __inner)) => {
                    if let ::core::option::Option::Some(__tag_val) = __value.get(#t).cloned() {
                        __inner.insert(::std::string::String::from(#t), __tag_val);
                    }
                    __value = ::downbeat::__private::Value::Object(__inner);
                }
                ::core::option::Option::Some(::downbeat::__private::Value::Null) => {
                    if let ::downbeat::__private::Value::Object(ref mut __map) = __value {
                        __map.retain(|__k, _| __k == #t);
                    }
                }
                _ => {}
            }
        }
    } else {
        quote! {
            if let (::core::option::Option::Some(__id), ::core::option::Option::Some(__slot)) =
                (__id, __value.get_mut(#v_written))
            {
                *__slot = __id;
            }
        }
    };
    Some(quote! {
        #(#v_cfgs)*
        Self::#v_ident(#(#f_cfgs)* __f0) => {
            #(#f_cfgs)*
            {
                let __id = (&::downbeat::__private::FieldIdentity(__f0)).nested_identity();
                #apply
            }
        }
    })
}

fn enum_tuple_arm(
    v_ident: &syn::Ident,
    v_written: &str,
    v_cfgs: &[&syn::Attribute],
    unnamed: &syn::FieldsUnnamed,
    tagging: EnumTagging<'_>,
) -> Option<TokenStream> {
    // Internally tagged tuple variants are not supported by serde.
    if tagging.is_internally_tagged() {
        return None;
    }
    let fields: Vec<_> = unnamed
        .unnamed
        .iter()
        .enumerate()
        .map(|(index, field)| (format_ident!("__f{index}"), cfg_attrs(&field.attrs), serde_options(&field.attrs)))
        .collect();
    if fields.iter().any(|(_, _, opts)| opts.has_any(&["skip_serializing_if"])) {
        return None;
    }
    let mut bindings = Vec::new();
    let mut patches = Vec::new();
    let mut has_nested = false;
    for (binding, cfgs, opts) in &fields {
        if opts.has_any(&["skip", "skip_serializing"]) {
            bindings.push(quote!(#(#cfgs)* _));
            continue;
        }
        let custom = opts.has_any(&["with", "serialize_with"]);
        if custom {
            bindings.push(quote!(#(#cfgs)* _));
        } else {
            has_nested = true;
            bindings.push(quote!(#(#cfgs)* #binding));
        }
        patches.push(tuple_slot_patch(&quote!(#binding), cfgs, custom));
    }
    if !has_nested {
        return None;
    }
    let payload = tagging.payload(v_written);
    Some(quote! {
        #(#v_cfgs)*
        Self::#v_ident(#(#bindings),*) => {
            if let ::core::option::Option::Some(::downbeat::__private::Value::Array(__items)) = #payload {
                #[allow(unused_mut, unused_assignments)]
                let mut __index: usize = 0;
                #(#patches)*
            }
        }
    })
}

fn enum_named_arm(
    v_ident: &syn::Ident,
    v_written: &str,
    v_cfgs: &[&syn::Attribute],
    named: &syn::FieldsNamed,
    fields_rule: Option<&str>,
    tagging: EnumTagging<'_>,
) -> Option<TokenStream> {
    let mut bindings = Vec::new();
    let mut patches = Vec::new();
    for field in &named.named {
        let ident = field.ident.as_ref().expect("named variant field");
        let cfgs = cfg_attrs(&field.attrs);
        let opts = serde_options(&field.attrs);
        if opts.has_any(&["skip", "skip_serializing", "with", "serialize_with"]) {
            continue;
        }
        let rust_name = ident.to_string().trim_start_matches("r#").to_owned();
        bindings.push(quote!(#(#cfgs)* #ident));
        if opts.flatten.is_some() {
            patches.push(quote! {
                #(#cfgs)*
                #[allow(clippy::collapsible_if)]
                if let ::core::option::Option::Some(__id) =
                    (&::downbeat::__private::FieldIdentity(#ident)).nested_identity()
                {
                    if let ::core::result::Result::Ok(::downbeat::__private::Value::Object(__raw)) =
                        ::downbeat::__private::to_value(#ident)
                    {
                        match __id {
                            ::downbeat::__private::Value::Object(__id_map) => {
                                for __key in __raw.keys() {
                                    if !__id_map.contains_key(__key) {
                                        __map.remove(__key);
                                    }
                                }
                                for (__key, __val) in __id_map {
                                    if let ::core::option::Option::Some(__slot) = __map.get_mut(&__key) {
                                        *__slot = __val;
                                    }
                                }
                            }
                            ::downbeat::__private::Value::Null => {
                                for __key in __raw.keys() {
                                    __map.remove(__key);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            });
        } else {
            let written = opts
                .rename
                .serialize
                .clone()
                .unwrap_or_else(|| fields_rule.map_or_else(|| rust_name.clone(), |rule| renamed(rule, &rust_name)));
            patches.push(quote! {
                #(#cfgs)*
                if let (::core::option::Option::Some(__id), ::core::option::Option::Some(__slot)) = (
                    (&::downbeat::__private::FieldIdentity(#ident)).nested_identity(),
                    __map.get_mut(#written),
                ) {
                    *__slot = __id;
                }
            });
        }
    }
    if patches.is_empty() {
        return None;
    }
    let payload = tagging.payload(v_written);
    Some(quote! {
        #(#v_cfgs)*
        Self::#v_ident { #(#bindings,)* .. } => {
            if let ::core::option::Option::Some(::downbeat::__private::Value::Object(__map)) = #payload {
                #(#patches)*
            }
        }
    })
}
