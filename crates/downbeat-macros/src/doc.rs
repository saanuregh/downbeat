//! A function's or field's doc comment, as the console shows it.

use syn::{Attribute, Expr, ExprLit, Lit, Meta};

/// The text of the `///` lines (`#[doc = "…"]`), each without the one space after `///`, joined
/// with newlines and trimmed; `None` when there is none.
pub(crate) fn doc_text(attributes: &[Attribute]) -> Option<String> {
    let lines: Vec<String> = attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"))
        .filter_map(|attribute| match &attribute.meta {
            Meta::NameValue(pair) => match &pair.value {
                Expr::Lit(ExprLit { lit: Lit::Str(text), .. }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
        .flat_map(|text| {
            text.split('\n')
                .map(|line| line.strip_prefix(' ').unwrap_or(line).trim_end().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    let text = lines.join("\n");
    let text = text.trim_matches('\n');
    (!text.trim().is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::doc_text;

    fn attributes(item: proc_macro2::TokenStream) -> Vec<syn::Attribute> {
        syn::parse2::<syn::ItemFn>(item).unwrap().attrs
    }

    #[test]
    fn joins_the_lines_and_keeps_paragraphs() {
        let found = doc_text(&attributes(quote::quote! {
            /// Reads the broker's list.
            /// ICICI's comes from `tickerconnect`.
            ///
            ///   Indented stays indented.
            #[inline]
            fn read() {}
        }));
        assert_eq!(
            found.as_deref(),
            Some("Reads the broker's list.\nICICI's comes from `tickerconnect`.\n\n  Indented stays indented.")
        );
    }

    #[test]
    fn reads_block_comments_and_doc_attributes() {
        let found = doc_text(&attributes(quote::quote! {
            #[doc = "First."]
            /** Second. */
            fn read() {}
        }));
        assert_eq!(found.as_deref(), Some("First.\nSecond."));
    }

    #[test]
    fn none_without_a_comment_or_with_an_empty_one() {
        assert_eq!(doc_text(&attributes(quote::quote! { fn read() {} })), None);
        assert_eq!(doc_text(&attributes(quote::quote! { #[doc = ""] fn read() {} })), None);
    }
}
