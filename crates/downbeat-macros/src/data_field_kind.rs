//! `FieldKind` generation and `FieldProbe` emission for `#[derive(TaskData)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::Fields;

use crate::data::{cfg_attrs, mentions_any, mentions_non_static_lifetime};
use crate::data_identity::is_phantom_data;
use crate::serde_attrs::{SerdeOptions, serde_options};

/// Whether `#[derive(TaskData)]` may safely pass `ty` to `FieldProbe::<#ty>`.
pub(crate) fn can_inspect_field(
    ty: &syn::Type,
    options: &SerdeOptions,
    converted: bool,
    generic_params: &[&syn::Ident],
) -> bool {
    let own_way = options.has_any(&[
        "with",
        "deserialize_with",
        "serialize_with",
        "skip",
        "skip_deserializing",
        "skip_serializing",
    ]);
    let plain_type = mentions_any(ty, generic_params) || mentions_non_static_lifetime(ty);
    !(converted || own_way || plain_type)
}

/// Emits the autoderef `FieldProbe::<#ty>` block producing a `FieldMeta` at `depth`.
pub(crate) fn probe_field_meta(ty: &syn::Type, depth: &TokenStream) -> TokenStream {
    quote! {{
        #[allow(unused_imports)]
        use ::downbeat::__private::{
            KnownFieldProbe as _, SerdeFieldProbe as _, WrappedFieldProbe as _,
        };
        #[allow(clippy::needless_borrow)]
        (&&&::downbeat::__private::FieldProbe::<#ty>::new()).__downbeat_field_meta(#depth)
    }}
}

/// `impl FieldKind` method body for a single-field or `#[serde(transparent)]` newtype struct,
/// delegating `kind` (and `allows_missing` only when `transparent`) with recursion depth guarding.
pub(crate) fn delegated_field_kind(ty: &syn::Type, cfgs: &[&syn::Attribute], transparent: bool) -> TokenStream {
    let probe = probe_field_meta(ty, &quote!(__depth + 1));
    let allows_missing = if transparent { quote!(__inner.allows_missing) } else { quote!(false) };
    let delegate = quote! {
        let __inner = #probe;
        ::downbeat::__private::FieldMeta {
            kind: __inner.kind,
            canonical_type_name: ::core::option::Option::None,
            allows_missing: #allows_missing,
        }
    };
    let body = if cfgs.is_empty() {
        delegate
    } else {
        quote! {
            #(#cfgs)*
            {
                return { #delegate };
            }
            #[allow(unreachable_code)]
            ::downbeat::__private::FieldMeta::any()
        }
    };
    quote! {
        fn field_meta(__depth: u8) -> ::downbeat::__private::FieldMeta {
            if __depth >= ::downbeat::__private::MAX_FIELD_KIND_DEPTH {
                return ::downbeat::__private::FieldMeta::any();
            }
            #body
        }
    }
}

/// `impl FieldKind` body for a tuple struct:
/// - `Some(methods)` for an inspectable single-field/`#[serde(transparent)]` newtype (delegates to
///   its inner type; `allows_missing` delegates only when `#[serde(transparent)]`), or for a
///   non-transparent multi-field / empty tuple struct (`FieldMeta::any()`);
/// - `None` when a transparent tuple struct's inner field cannot be resolved uniquely or when the
///   single written field cannot be inspected (e.g. `struct Boxed<T>(T)` or `#[serde(with = ...)]`),
///   omitting `impl FieldKind` so `FieldProbe` falls through to `SerdeFieldProbe` instead of
///   shadowing it.
pub(crate) fn unnamed_field_kind(
    unnamed: &syn::FieldsUnnamed,
    container: &SerdeOptions,
    generic_params: &[&syn::Ident],
) -> Option<TokenStream> {
    let transparent = container.has_any(&["transparent"]);
    let single = if unnamed.unnamed.len() == 1 {
        Some(&unnamed.unnamed[0])
    } else if transparent {
        let written: Vec<&syn::Field> = unnamed
            .unnamed
            .iter()
            .filter(|field| {
                !is_phantom_data(&field.ty) && !serde_options(&field.attrs).has_any(&["skip", "skip_serializing"])
            })
            .collect();
        (written.len() == 1).then(|| written[0])
    } else {
        None
    };

    let Some(candidate) = single else {
        return (!transparent).then(any_field_kind);
    };
    let options = serde_options(&candidate.attrs);
    if !can_inspect_field(&candidate.ty, &options, false, generic_params) {
        return None;
    }
    let cfgs = cfg_attrs(&candidate.attrs);
    Some(delegated_field_kind(&candidate.ty, &cfgs, transparent))
}

/// `impl FieldKind` body for an enum: unit-only externally tagged enums collect their round-tripping
/// serialized variant names directly without a synthetic deserializer probe; all other enums emit
/// `FieldMeta::any()`.
pub(crate) fn enum_field_kind(data: &syn::DataEnum, container: &SerdeOptions) -> TokenStream {
    if container.has_any(&["untagged", "tag"]) || data.variants.is_empty() {
        return any_field_kind();
    }
    let mut pushes = Vec::new();
    for variant in &data.variants {
        let v_opts = serde_options(&variant.attrs);
        let skipped_read = v_opts.has_any(&["skip", "skip_deserializing"]);
        if !skipped_read && (!matches!(variant.fields, Fields::Unit) || v_opts.has_any(&["untagged"])) {
            return any_field_kind();
        }
        if skipped_read || v_opts.has_any(&["skip_serializing", "other"]) {
            continue;
        }
        let v_cfgs = cfg_attrs(&variant.attrs);
        let v_ident = &variant.ident;
        pushes.push(quote! {
            #(#v_cfgs)*
            ::downbeat::__private::push_unit_variant::<Self>(&mut __values, &Self::#v_ident);
        });
    }
    if pushes.is_empty() {
        return any_field_kind();
    }
    quote! {
        fn field_meta(_depth: u8) -> ::downbeat::__private::FieldMeta {
            #[allow(unused_mut)]
            let mut __values = ::std::vec::Vec::new();
            #(#pushes)*
            if __values.is_empty() {
                ::downbeat::__private::FieldMeta::any()
            } else {
                ::downbeat::__private::FieldMeta::of(::downbeat::__private::FieldType::Choice(__values))
            }
        }
    }
}

pub(crate) fn any_field_kind() -> TokenStream {
    quote! {
        fn field_meta(_depth: u8) -> ::downbeat::__private::FieldMeta {
            ::downbeat::__private::FieldMeta::any()
        }
    }
}
