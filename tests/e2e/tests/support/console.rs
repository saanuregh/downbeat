//! The console as a person uses it: a browser-like client with a cookie jar that reads pages by
//! their `data-test` hooks and posts forms with the session's CSRF token. Also the server
//! serving the console in `DOWNBEAT_LOCAL` mode, and opening and sealing the console's encrypted cookies
//! with its key, as the console does.

use cookie::{Cookie, CookieJar, Key};
use downbeat_e2e::ScheduleGroup;
use reqwest::header::HeaderMap;
use scraper::{Html, Selector};
use serde_json::Value;

use super::{App, Database, free_port};

/// The server of the test product with a worker, serving the console in `DOWNBEAT_LOCAL` mode, and a
/// console client for it.
pub async fn local_console(database: &Database) -> (App, Console) {
    local_console_in(database, ScheduleGroup::Base).await
}

/// The same, with this group's schedules too.
pub async fn local_console_in(database: &Database, schedules: ScheduleGroup) -> (App, Console) {
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let env = [("DOWNBEAT_QUEUES", "default=2"), ("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LISTEN", &listen)];
    let app = App::with_env(database, &["server", "worker"], schedules, &env);
    let base = format!("http://{listen}");
    super::wait_until_up(&base).await;
    (app, Console::new(&base))
}

/// A fresh database and [`local_console`] on it.
pub async fn fresh_local_console() -> (Database, App, Console) {
    let database = Database::fresh().await;
    let (app, console) = local_console(&database).await;
    (database, app, console)
}

/// A person's browser on the console: keeps the cookies it is given, and follows no redirect by
/// itself, so a test sees each one.
pub struct Console {
    pub base: String,
    http: reqwest::Client,
    jar: std::sync::Arc<reqwest::cookie::Jar>,
}

/// A page as the console answered it.
pub struct Page {
    pub status: u16,
    pub headers: HeaderMap,
    pub html: Html,
}

impl Console {
    pub fn new(base: &str) -> Console {
        let jar = std::sync::Arc::new(reqwest::cookie::Jar::default());
        let http = reqwest::Client::builder()
            .cookie_provider(jar.clone())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Console { base: base.to_owned(), http, jar }
    }

    /// The same, holding this cookie (`name=value`), such as a session from `fake_provider::sign_in`.
    pub fn with_cookie(base: &str, cookie: &str) -> Console {
        let console = Console::new(base);
        console.jar.add_cookie_str(cookie, &base.parse().unwrap());
        console
    }

    /// The page at `path`, whatever its status.
    pub async fn get(&self, path: &str) -> Page {
        let response = self.http.get(format!("{}{path}", self.base)).send().await.unwrap();
        Page::read(response).await
    }

    /// The page at `path`, which must answer 200.
    pub async fn page(&self, path: &str) -> Page {
        let page = self.get(path).await;
        assert_eq!(page.status, 200, "{path}:\n{}", page.html.html());
        page
    }

    /// `path` as `live.js` asks for it to refresh a live section, whatever its answer.
    pub async fn refresh(&self, path: &str) -> reqwest::Response {
        self.http.get(format!("{}{path}", self.base)).header("X-Downbeat-Partial", "1").send().await.unwrap()
    }

    /// What the search reads of `path`, without the frame.
    pub async fn part(&self, path: &str) -> Page {
        Page::read(self.refresh(path).await).await
    }

    /// Posts these fields to `path` as a form, as they are: add the CSRF token yourself.
    pub async fn post(&self, path: &str, fields: &[(&str, &str)]) -> reqwest::Response {
        self.http.post(format!("{}{path}", self.base)).form(fields).send().await.unwrap()
    }

    /// The session's CSRF token, read from the console's overview.
    pub async fn csrf(&self) -> String {
        let page = self.page("/").await;
        page.attribute("meta[name=\"csrf-token\"]", "content").expect("every page carries the CSRF token")
    }

    /// Posts an action's form with the CSRF token and returns its preview page.
    pub async fn preview(&self, path: &str, fields: &[(&str, &str)]) -> Page {
        let csrf = self.csrf().await;
        let mut posted = fields.to_vec();
        posted.push(("csrf", &csrf));
        Page::read(self.post(path, &posted).await).await
    }

    /// Does an action as a person does: posts its form, reads the preview, posts the preview's
    /// confirm form (the same fields, `confirm=yes` and the CSRF token), and follows the redirect.
    /// Returns the page it ends on.
    pub async fn act(&self, path: &str, fields: &[(&str, &str)]) -> Page {
        let preview = self.preview(path, fields).await;
        assert_eq!(preview.status, 200, "the preview of {path}:\n{}", preview.html.html());
        let (action, fields) = preview.press("confirm");
        let done = self.post(&action, &borrowed(&fields)).await;
        assert_eq!(done.status(), 303, "the confirmed {path} redirects to its result");
        let location = done.headers()["location"].to_str().unwrap().to_owned();
        self.get(&location).await
    }

    /// Presses the preview's Back button.
    pub async fn back(&self, preview: &Page) -> Page {
        let (action, fields) = preview.press("back");
        Page::read(self.post(&action, &borrowed(&fields)).await).await
    }
}

fn borrowed(fields: &[(String, String)]) -> Vec<(&str, &str)> {
    fields.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect()
}

impl Page {
    async fn read(response: reqwest::Response) -> Page {
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let text = response.text().await.unwrap();
        let page = Page { status, headers, html: Html::parse_document(&text) };
        page.assert_ids_are_unique();
        page
    }

    /// Every `id` on the page names one element: a live section's refresh puts the keyboard focus
    /// back on the element with the focused one's id, so a repeated id would move it elsewhere.
    fn assert_ids_are_unique(&self) {
        let selector = Selector::parse("[id]").unwrap();
        let mut seen = std::collections::HashSet::new();
        for element in self.html.select(&selector) {
            let id = element.value().attr("id").unwrap();
            assert!(seen.insert(id), "the id {id:?} is on more than one element");
        }
    }

    /// Where the preview's confirm form posts, and what it posts when its button with this
    /// `data-test` hook is pressed: its fields and the button's own.
    fn press(&self, button: &str) -> (String, Vec<(String, String)>) {
        let form = Selector::parse("[data-test=\"confirm-form\"]").unwrap();
        let form = self.html.select(&form).next().unwrap_or_else(|| panic!("no confirm form:\n{}", self.html.html()));
        let unchosen = ":not([type=radio]:not([checked])):not([type=checkbox]:not([checked]))";
        let inputs = Selector::parse(&format!("input[name]{unchosen}")).unwrap();
        let options = Selector::parse("option[selected], option:first-child").unwrap();
        // A list posts its chosen option, or its first.
        let lists = Selector::parse("select[name]").unwrap();
        let lists = form.select(&lists).map(|list| {
            let options: Vec<_> = list.select(&options).map(|option| option.value()).collect();
            let chosen = options.iter().find(|option| option.attr("selected").is_some()).or(options.first());
            let value = chosen.and_then(|option| option.attr("value")).unwrap_or_default();
            (list.value().attr("name").unwrap().to_owned(), value.to_owned())
        });
        let pressed = Selector::parse(&format!("button[name][data-test=\"{button}\"]")).unwrap();
        let pressed = form.select(&pressed).next().unwrap_or_else(|| panic!("no button {button} with a field"));
        let fields = form.select(&inputs).chain([pressed]).map(|input| {
            let value = input.value();
            (value.attr("name").unwrap().to_owned(), value.attr("value").unwrap_or_default().to_owned())
        });
        (form.value().attr("action").expect("a form's address").to_owned(), fields.chain(lists).collect())
    }

    /// The text of the first element with this `data-test` hook, trimmed.
    pub fn text(&self, hook: &str) -> Option<String> {
        self.texts(hook).into_iter().next()
    }

    /// The text of every element with this `data-test` hook, trimmed.
    pub fn texts(&self, hook: &str) -> Vec<String> {
        let selector = Selector::parse(&format!("[data-test=\"{hook}\"]")).unwrap();
        self.html.select(&selector).map(|element| element.text().collect::<String>().trim().to_owned()).collect()
    }

    /// The name and value of every field `selector` (CSS) matches, but for boxes that are not ticked.
    pub fn fields(&self, selector: &str) -> Vec<(String, String)> {
        let selector = Selector::parse(selector).unwrap();
        let fields = self.html.select(&selector).map(|field| field.value());
        fields
            .filter(|field| field.attr("type") != Some("checkbox") || field.attr("checked").is_some())
            .map(|field| (field.attr("name").unwrap().to_owned(), field.attr("value").unwrap_or_default().to_owned()))
            .collect()
    }

    /// The attribute `name` of the first element `selector` (CSS) matches.
    pub fn attribute(&self, selector: &str, name: &str) -> Option<String> {
        let selector = Selector::parse(selector).unwrap();
        self.html.select(&selector).next().and_then(|element| element.value().attr(name).map(str::to_owned))
    }

    /// The page's `<title>`.
    pub fn title(&self) -> String {
        let selector = Selector::parse("title").unwrap();
        self.html.select(&selector).next().map_or_default(|title| title.text().collect())
    }
}

/// What an encrypted cookie (`name=value`) holds, or `None` when this key does not open it.
pub fn open(key: &[u8], pair: &str) -> Option<Value> {
    let mut jar = CookieJar::new();
    let cookie = Cookie::parse_encoded(pair.to_owned()).ok()?;
    let name = cookie.name().to_owned();
    jar.add_original(cookie);
    let opened = jar.private(&Key::from(key)).get(&name)?;
    serde_json::from_str(opened.value()).ok()
}

/// `value` encrypted with this key as the cookie `name`, as `name=value` for a `cookie` header.
pub fn seal(key: &[u8], name: &str, value: &Value) -> String {
    let mut jar = CookieJar::new();
    jar.private_mut(&Key::from(key)).add(Cookie::new(name.to_owned(), value.to_string()));
    let sealed = jar.get(name).unwrap();
    format!("{}={}", sealed.name(), sealed.value())
}

/// The `Set-Cookie` headers of a response for the cookie `name`, whole.
pub fn set_cookies(response: &reqwest::Response, name: &str) -> Vec<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter(|value| value.starts_with(&format!("{name}=")))
        .map(str::to_owned)
        .collect()
}
