//! The header of a page, the same on every page: its title with the page's actions at the right, what it is
//! about, a line of facts, and its state, a word and then a sentence. A section's title has the same parts.
//!
//! On a page whose state or actions change, the header is inside its live section. Its links and buttons
//! need an `id` there, because `live.js` gives the focus back by it.

use maud::{Html, Output, ToHtml, html};

use super::components::breakable;

/// A page's header.
#[derive(Default)]
pub(crate) struct Header {
    title: String,
    /// The tone of a title that is an answer, and what is said beside it.
    verdict: Option<(&'static str, Option<String>)>,
    about: Option<String>,
    facts: Vec<Html>,
    states: Vec<Html>,
    counts: Vec<Html>,
    actions: Option<Html>,
    /// Whether the page's filters come next, which bring their own space.
    over_filters: bool,
}

impl Header {
    pub(crate) fn new(title: impl Into<String>) -> Header {
        Header { title: title.into(), ..Header::default() }
    }

    /// A title that says how things are, such as "5 of 134 tasks are not done". `tone` colours its mark, as a
    /// badge's does, and `said` stands beside it.
    pub(crate) fn verdict(title: impl Into<String>, tone: &'static str, said: Option<String>) -> Header {
        Header { verdict: Some((tone, said)), ..Header::new(title) }
    }

    /// What the thing is, in its author's words.
    pub(crate) fn about(mut self, about: Option<&str>) -> Header {
        self.about = about.map(str::to_owned);
        self
    }

    /// One more fact: what it belongs to, when it is, how much there is of it.
    pub(crate) fn fact(mut self, fact: impl ToHtml) -> Header {
        self.facts.push(fact.to_html());
        self
    }

    /// Several facts at once.
    pub(crate) fn facts(self, facts: impl IntoIterator<Item = impl ToHtml>) -> Header {
        facts.into_iter().fold(self, Header::fact)
    }

    /// One more line of state, the most lasting first: its `badge`, then what it `says`. `test` is its
    /// `data-test` hook.
    pub(crate) fn state(mut self, test: &str, badge: impl ToHtml, says: impl ToHtml) -> Header {
        self.states.push(state(test, badge, says));
        self
    }

    /// Whether anything is said of its state yet.
    pub(crate) fn has_state(&self) -> bool {
        !self.states.is_empty()
    }

    /// One more count, such as "2 succeeded"; the counts share a line.
    pub(crate) fn count(mut self, badge: impl ToHtml) -> Header {
        self.counts.push(badge.to_html());
        self
    }

    /// What can be done here: the main action first, one that throws work away last.
    pub(crate) fn actions(mut self, actions: impl ToHtml) -> Header {
        self.actions = Some(actions.to_html());
        self
    }

    pub(crate) fn over_filters(mut self) -> Header {
        self.over_filters = true;
        self
    }
}

impl ToHtml for Header {
    fn append_html_to(&self, output: &mut Output) {
        let Header { title, verdict, about, facts, states, counts, actions, over_filters } = self;
        output.push(html! {
            header.head.over-filters[*over_filters] {
                @match verdict {
                    Some((tone, said)) => {
                        h1 class=(format!("verdict {tone}")) data-test="heading" {
                            (title) @if let Some(said) = said { " " span.said data-test="said" { (said) } }
                        }
                    }
                    None => h1 data-test="heading" { (breakable(title)) },
                }
                @if let Some(about) = about { p.about data-test="description" { (about) } }
                (facts_line(facts))
                @if !states.is_empty() || !counts.is_empty() {
                    div.state-lines {
                        @for state in states { (state) }
                        @if !counts.is_empty() {
                            div.together data-test="tally" { @for count in counts { (count) " " } }
                        }
                    }
                }
                @if let Some(actions) = actions { div.actions { (actions) } }
            }
        });
    }
}

/// The title of a section of a page: its name, its facts beside it, its buttons or its filter at the right,
/// and its state under it.
#[derive(Default)]
pub(crate) struct SectionHead {
    title: Html,
    facts: Vec<Html>,
    states: Vec<Html>,
    actions: Option<Html>,
}

impl SectionHead {
    pub(crate) fn new(title: impl ToHtml) -> SectionHead {
        SectionHead { title: title.to_html(), ..SectionHead::default() }
    }

    pub(crate) fn fact(mut self, fact: impl ToHtml) -> SectionHead {
        self.facts.push(fact.to_html());
        self
    }

    pub(crate) fn state(mut self, test: &str, badge: impl ToHtml, says: impl ToHtml) -> SectionHead {
        self.states.push(state(test, badge, says));
        self
    }

    pub(crate) fn actions(mut self, actions: impl ToHtml) -> SectionHead {
        self.actions = Some(actions.to_html());
        self
    }
}

impl ToHtml for SectionHead {
    fn append_html_to(&self, output: &mut Output) {
        let SectionHead { title, facts, states, actions } = self;
        output.push(html! {
            div.section-head {
                h2 { (title) }
                (facts_line(facts))
                @if !states.is_empty() { div.state-lines { @for state in states { (state) } } }
                @if let Some(actions) = actions { div.actions { (actions) } }
            }
        });
    }
}

fn facts_line(facts: &[Html]) -> Html {
    html! {
        @if !facts.is_empty() {
            p.facts-line data-test="facts" { @for fact in facts { span { (fact) } " " } }
        }
    }
}

fn state(test: &str, badge: impl ToHtml, says: impl ToHtml) -> Html {
    html! {
        div.state data-test=(test) { (badge) " " span.says { (says) } }
    }
}
