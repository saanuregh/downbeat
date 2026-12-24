//! Resilient `#[serde(…)]` attribute inspection for `#[derive(TaskData)]`.
//!
//! Splits each `#[serde(…)]` token list on top-level commas so an unfamiliar or malformed option
//! never hides options written after it (such as `default`, `skip_serializing`, or `flatten`).

use proc_macro2::{Delimiter, TokenStream, TokenTree};

/// A name serde gives one way when written and maybe another when read.
#[derive(Default)]
pub(crate) struct BothWays {
    pub(crate) serialize: Option<String>,
    pub(crate) deserialize: Option<String>,
}

impl BothWays {
    fn set_both(&mut self, value: String) {
        self.serialize = Some(value.clone());
        self.deserialize = Some(value);
    }
}

/// The `#[serde(…)]` options of a field, variant, or container that `TaskData` reads.
#[derive(Default)]
pub(crate) struct SerdeOptions {
    pub(crate) names: Vec<String>,
    pub(crate) rename: BothWays,
    pub(crate) rename_all: BothWays,
    pub(crate) rename_all_fields: BothWays,
    pub(crate) tag: Option<String>,
    pub(crate) content: Option<String>,
    pub(crate) flatten: Option<proc_macro2::Span>,
}

impl SerdeOptions {
    pub(crate) fn has_any(&self, names: &[&str]) -> bool {
        self.names.iter().any(|name| names.contains(&name.as_str()))
    }

    fn both_ways_mut(&mut self, name: &str) -> Option<&mut BothWays> {
        match name {
            "rename" => Some(&mut self.rename),
            "rename_all" => Some(&mut self.rename_all),
            "rename_all_fields" => Some(&mut self.rename_all_fields),
            _ => None,
        }
    }
}

pub(crate) fn serde_options(attributes: &[syn::Attribute]) -> SerdeOptions {
    let mut options = SerdeOptions::default();
    for attribute in attributes.iter().filter(|a| a.path().is_ident("serde")) {
        let syn::Meta::List(list) = &attribute.meta else { continue };
        for item in split_top_level_commas(list.tokens.clone()) {
            parse_serde_item(&item, &mut options);
        }
    }
    options
}

fn parse_serde_item(tokens: &[TokenTree], options: &mut SerdeOptions) {
    let Some(TokenTree::Ident(ident)) = tokens.first() else { return };
    let name = ident.to_string();
    if name == "flatten" {
        options.flatten = Some(ident.span());
    }
    options.names.push(name.clone());
    match tokens.get(1) {
        Some(TokenTree::Punct(punct)) if punct.as_char() == '=' => {
            let Some(value) = parse_str_literal(&tokens[2..]) else { return };
            if let Some(both) = options.both_ways_mut(&name) {
                both.set_both(value);
            } else if name == "tag" {
                options.tag = Some(value);
            } else if name == "content" {
                options.content = Some(value);
            }
        }
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
            if let Some(both) = options.both_ways_mut(&name) {
                parse_both_ways(group.stream(), both);
            }
        }
        _ => {}
    }
}

fn parse_both_ways(stream: TokenStream, both: &mut BothWays) {
    for sub in split_top_level_commas(stream) {
        let Some(TokenTree::Ident(way)) = sub.first() else { continue };
        let Some(TokenTree::Punct(eq)) = sub.get(1) else { continue };
        if eq.as_char() != '=' {
            continue;
        }
        let Some(value) = parse_str_literal(&sub[2..]) else { continue };
        if way == "serialize" {
            both.serialize = Some(value);
        } else if way == "deserialize" {
            both.deserialize = Some(value);
        }
    }
}

fn split_top_level_commas(stream: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for token in stream {
        if matches!(&token, TokenTree::Punct(punct) if punct.as_char() == ',') {
            if !current.is_empty() {
                parts.push(std::mem::take(&mut current));
            }
        } else {
            current.push(token);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn parse_str_literal(tokens: &[TokenTree]) -> Option<String> {
    let stream: TokenStream = tokens.iter().cloned().collect();
    syn::parse2::<syn::LitStr>(stream).ok().map(|lit| lit.value())
}

/// A field or variant's name under a `rename_all` rule, as serde applies it; an unknown rule,
/// which serde refuses by itself, leaves the name as it is.
pub(crate) fn renamed(rule: &str, name: &str) -> String {
    let pascal = || {
        let mut pascal = String::new();
        let mut capitalize = true;
        for ch in name.chars() {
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
        "UPPERCASE" | "SCREAMING_SNAKE_CASE" => name.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let pascal = pascal();
            let mut chars = pascal.chars();
            chars.next().map_or_default(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
        }
        "kebab-case" => name.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => name.to_ascii_uppercase().replace('_', "-"),
        // "lowercase", "snake_case" and any unknown rule.
        _ => name.to_owned(),
    }
}

/// A variant's name under an enum container's `rename_all` rule, as serde applies it to
/// PascalCase variant names (splitting camel boundaries and turning `_` into `-` for kebab rules).
pub(crate) fn renamed_variant(rule: &str, variant: &str) -> String {
    let snake = || {
        let mut out = String::new();
        for (index, ch) in variant.char_indices() {
            if index > 0 && ch.is_uppercase() {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        }
        out
    };
    match rule {
        "lowercase" => variant.to_ascii_lowercase(),
        "UPPERCASE" => variant.to_ascii_uppercase(),
        "snake_case" => snake(),
        "SCREAMING_SNAKE_CASE" => snake().to_ascii_uppercase(),
        "kebab-case" => snake().replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake().to_ascii_uppercase().replace('_', "-"),
        "camelCase" => {
            let mut chars = variant.chars();
            chars.next().map_or_default(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
        }
        // "PascalCase" and any unknown rule.
        _ => variant.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use syn::DeriveInput;

    use super::{renamed, renamed_variant, serde_options};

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
    fn each_rename_all_rule_names_a_variant_as_serde_does() {
        let cases = [
            ("lowercase", "orderplaced"),
            ("UPPERCASE", "ORDERPLACED"),
            ("PascalCase", "OrderPlaced"),
            ("camelCase", "orderPlaced"),
            ("snake_case", "order_placed"),
            ("SCREAMING_SNAKE_CASE", "ORDER_PLACED"),
            ("kebab-case", "order-placed"),
            ("SCREAMING-KEBAB-CASE", "ORDER-PLACED"),
        ];
        for (rule, expected) in cases {
            assert_eq!(renamed_variant(rule, "OrderPlaced"), expected, "{rule}");
        }
        assert_eq!(renamed_variant("kebab-case", "V1_beta"), "v1-beta");
        assert_eq!(renamed_variant("SCREAMING-KEBAB-CASE", "V1_beta"), "V1-BETA");
    }

    #[test]
    fn serde_options_keeps_parsing_after_malformed_or_unfamiliar_items() {
        let item: DeriveInput = syn::parse_quote! {
            #[serde(
                rename(serialize = "s", bad_entry = 123, deserialize = "d"),
                weird(foo, bar = ?),
                tag = "kind",
                content = "data",
                default,
                skip_serializing,
                flatten
            )]
            struct S;
        };
        let opts = serde_options(&item.attrs);
        assert_eq!(opts.rename.serialize.as_deref(), Some("s"));
        assert_eq!(opts.rename.deserialize.as_deref(), Some("d"));
        assert_eq!(opts.tag.as_deref(), Some("kind"));
        assert_eq!(opts.content.as_deref(), Some("data"));
        assert!(opts.has_any(&["default"]));
        assert!(opts.has_any(&["skip_serializing"]));
        assert!(opts.flatten.is_some());
    }
}
