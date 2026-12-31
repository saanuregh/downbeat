//! The filters above a list: one bar with Find, a select or a box for each filter, the rarer ones under
//! "More", and Clear. They live in the address: the bar is a form that submits by `GET`. `filters.js` applies
//! a filter as soon as it is chosen; without it, the bar has an Apply button.
//!
//! A filter that is not set shows a grey "any". A rarer one stands in the bar while it is set, however it was
//! set, so the bar always says all that narrows the list.

use maud::{Html, Output, ToHtml, html};

/// The id of the bar's form, for a control of it that stands elsewhere on the page.
pub(crate) const FORM: &str = "filters";

const LENS: Html = Html::from_already_escaped_const(include_str!("assets/lens.svg"));

/// One filter: its query parameter, its label, and its value in the address.
pub(crate) struct Field {
    name: &'static str,
    label: &'static str,
    value: String,
    control: Control,
    /// What the page takes when the address says nothing, where that is not any.
    usual: Option<String>,
    /// The filter whose value this one's belongs to.
    of: Option<&'static str>,
}

enum Control {
    Select { any: &'static str, groups: Vec<Group> },
    Typed { kind: &'static str, placeholder: &'static str },
}

/// Options of a select, each a value and its words, under a label when there are several groups.
struct Group {
    label: Option<&'static str>,
    options: Vec<(String, String)>,
}

impl Field {
    /// One of `options`, each a value of the address and its words, or any.
    pub(crate) fn select<V: Into<String>, W: Into<String>>(
        name: &'static str,
        label: &'static str,
        value: &str,
        options: impl IntoIterator<Item = (V, W)>,
    ) -> Field {
        let field = Field::new(name, label, value, Control::Select { any: "", groups: Vec::new() });
        field.options(None, options)
    }

    /// One of `names`, each its own words, or any.
    pub(crate) fn names<'n>(
        name: &'static str,
        label: &'static str,
        value: &str,
        names: impl IntoIterator<Item = &'n str>,
    ) -> Field {
        Field::select(name, label, value, names.into_iter().map(|name| (name, name)))
    }

    /// More options of a select, under a label of their own.
    pub(crate) fn group<V: Into<String>, W: Into<String>>(
        self,
        label: &'static str,
        options: impl IntoIterator<Item = (V, W)>,
    ) -> Field {
        self.options(Some(label), options)
    }

    fn options<V: Into<String>, W: Into<String>>(
        mut self,
        label: Option<&'static str>,
        options: impl IntoIterator<Item = (V, W)>,
    ) -> Field {
        if let Control::Select { groups, .. } = &mut self.control {
            let options: Vec<(String, String)> =
                options.into_iter().map(|(value, words)| (value.into(), words.into())).collect();
            if !options.is_empty() {
                groups.push(Group { label, options });
            }
        }
        self
    }

    /// The value that stands for any, where the page narrows the list without one.
    pub(crate) fn any(mut self, value: &'static str) -> Field {
        if let Control::Select { any, .. } = &mut self.control {
            *any = value;
        }
        self
    }

    pub(crate) fn text(name: &'static str, label: &'static str, value: &str, placeholder: &'static str) -> Field {
        Field::new(name, label, value, Control::Typed { kind: "text", placeholder })
    }

    pub(crate) fn date(name: &'static str, label: &'static str, value: &str) -> Field {
        Field::new(name, label, value, Control::Typed { kind: "date", placeholder: "" })
    }

    /// A date and a time of day.
    pub(crate) fn time(name: &'static str, label: &'static str, value: &str) -> Field {
        Field::new(name, label, value, Control::Typed { kind: "datetime-local", placeholder: "" })
    }

    fn new(name: &'static str, label: &'static str, value: &str, control: Control) -> Field {
        Field { name, label, value: value.to_owned(), control, usual: None, of: None }
    }

    /// The value the page takes when the address says nothing. Clear leads back to it, and any has to be said.
    pub(crate) fn usual(mut self, value: impl Into<String>) -> Field {
        self.usual = Some(value.into());
        self
    }

    /// Its values belong to one value of the filter `name`, so choosing another there drops this one.
    pub(crate) fn of(mut self, name: &'static str) -> Field {
        self.of = Some(name);
        self
    }

    /// Whether the list is another than without it in the address.
    fn is_changed(&self) -> bool {
        self.usual.as_ref().map_or_else(|| self.is_set(), |usual| *usual != self.value)
    }

    fn is_set(&self) -> bool {
        match &self.control {
            Control::Select { any, .. } => self.value != *any,
            Control::Typed { .. } => !self.value.is_empty(),
        }
    }
}

impl ToHtml for Field {
    fn append_html_to(&self, output: &mut Output) {
        let id = format!("filter-{}", self.name);
        output.push(html! {
            label.field.any[!self.is_set()] {
                span { (self.label) }
                @match &self.control {
                    Control::Select { any, groups } => {
                        // What a link asks for may be gone from the definition, and still holds.
                        @let offered = groups.iter().flat_map(|group| &group.options).any(|(value, _)| *value == self.value);
                        select id=(id) name=(self.name) data-usual=[&self.usual] data-of=[self.of] {
                            option value=(any) selected[!self.is_set()] { "any" }
                            @if self.is_set() && !offered { option value=(self.value) selected { (self.value) } }
                            @for group in groups {
                                @match group.label {
                                    Some(label) => { optgroup label=(label) { (options(&group.options, &self.value)) } }
                                    None => { (options(&group.options, &self.value)) }
                                }
                            }
                        }
                    }
                    Control::Typed { kind, placeholder } => {
                        input id=(id) type=(kind) name=(self.name) value=(self.value) data-usual=[&self.usual]
                            placeholder=[(!placeholder.is_empty()).then_some(placeholder)];
                    }
                }
            }
        });
    }
}

fn options(options: &[(String, String)], chosen: &str) -> Html {
    html! {
        @for (value, words) in options { option value=(value) selected[value == chosen] { (words) } }
    }
}

/// The bar over a list.
#[derive(Default)]
pub(crate) struct FilterBar {
    path: String,
    /// Where Clear leads, when there is one.
    cleared: Option<String>,
    /// The names Find looks at, and what it is given.
    find: Option<(&'static str, String)>,
    fields: Vec<Field>,
    rarer: Vec<Field>,
    hidden: Option<Html>,
    action: Option<Html>,
}

impl FilterBar {
    /// The filters of the page at `path`.
    pub(crate) fn new(path: impl Into<String>) -> FilterBar {
        FilterBar { path: path.into(), ..FilterBar::default() }
    }

    /// Clear, which leads to `address`, while a filter is set.
    pub(crate) fn clear(mut self, address: impl Into<String>) -> FilterBar {
        self.cleared = Some(address.into());
        self
    }

    /// Find by part of a name, `names` saying what may have it: "task, pipeline or queue".
    pub(crate) fn find(mut self, names: &'static str, text: &str) -> FilterBar {
        self.find = Some((names, text.to_owned()));
        self
    }

    /// A filter that always stands in the bar.
    pub(crate) fn field(mut self, field: Field) -> FilterBar {
        self.fields.push(field);
        self
    }

    /// A filter that waits under "More" until it is set.
    pub(crate) fn rarer(mut self, field: Field) -> FilterBar {
        self.rarer.push(field);
        self
    }

    /// A filter that only links set: it stands in the bar while it is, and nowhere otherwise.
    pub(crate) fn linked(self, field: Field) -> FilterBar {
        if field.is_set() { self.rarer(field) } else { self }
    }

    /// Hidden fields the filters go along with, such as how the page is folded.
    pub(crate) fn hidden(mut self, hidden: Html) -> FilterBar {
        self.hidden = Some(hidden);
        self
    }

    /// The list's own button, at the right.
    pub(crate) fn action(mut self, action: impl ToHtml) -> FilterBar {
        self.action = Some(action.to_html());
        self
    }
}

impl ToHtml for FilterBar {
    fn append_html_to(&self, output: &mut Output) {
        let (set, waiting): (Vec<&Field>, Vec<&Field>) = self.rarer.iter().partition(|field| field.is_set());
        let found = self.find.as_ref().is_some_and(|(_, text)| !text.is_empty());
        let changed = found || self.fields.iter().chain(set.iter().copied()).any(Field::is_changed);
        // Several rarer filters may need a line of their own (`7-filters.css`).
        let class = match set.len() {
            0 | 1 => "filters joined",
            2 => "filters joined two",
            _ => "filters joined many",
        };
        output.push(html! {
            div.bar {
                form id=(FORM) class=(class) method="get" action=(self.path) autocomplete="off" data-test="filters" {
                    @if let Some(hidden) = &self.hidden { (hidden) }
                    @if let Some((names, text)) = &self.find { (find(names, text)) }
                    @for field in &self.fields { (field) }
                    span.extras {
                        @for field in &set { (field) }
                        @if !waiting.is_empty() {
                            details.more {
                                summary id="filter-more" { "More" }
                                div.panel { @for field in &waiting { (field) } }
                            }
                        }
                        noscript { button.apply { "Apply" } }
                        @if changed && let Some(cleared) = &self.cleared {
                            a.clear href=(cleared) id="clear-filters" data-test="clear" { "Clear" }
                        }
                    }
                }
                @if let Some(action) = &self.action { div.actions { (action) } }
            }
        });
    }
}

/// The same words on every page; which names it looks at is in its tip.
fn find(names: &str, text: &str) -> Html {
    html! {
        div.field.find title=(format!("Part of a name: {names}")) {
            input id="find" type="search" name="find" value=(text) placeholder="Find by name"
                aria-label=(format!("Find by name: {names}")) data-test="find";
            button aria-label="Find" { (LENS) }
        }
    }
}
