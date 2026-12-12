//! The car-app template document an app's AutoMobile SDK route returns (#3578, part of #2523):
//! `content call` against `content://<pkg>.automobile.carapptemplates`, its `Result: Bundle[...]`
//! output parsed into sessions, screens, templates, items, actions, action strips and tabs.
//! Pure: the command line and the parse; running it is the Android client's.
//!
//! Ported from AutoMobile's `parseCarAppTemplateCallOutput` and `CarAppTemplates` model. Where it
//! differs: the route's own writer (`CarAppTemplateDocument.kt`) defaults every list to empty and
//! `hasImage`, `browsable`, `hasIcon` and `active` to false, so a missing one reads that way here
//! (AutoMobile's schema rejects it). Unknown fields are ignored, as its `passthrough` keeps them.

use serde::Deserialize;

/// The document version this module reads.
pub const SCHEMA_VERSION: u32 = 1;

/// The route's authority suffix, after the package name.
pub const AUTHORITY_SUFFIX: &str = "automobile.carapptemplates";

/// The route's one method.
pub const METHOD: &str = "snapshot";

/// `content call`'s command line (the part after `adb shell`) for a package's route as an Android
/// user. `None` for a name that isn't a package name, so nothing reaches a shell unquoted.
pub fn command(user: u32, package: &str) -> Option<String> {
    let valid =
        !package.is_empty() && package.contains('.') && package.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_');
    valid.then(|| format!("content call --user {user} --uri content://{package}.{AUTHORITY_SUFFIX} --method {METHOD}"))
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub schema_version: u32,
    pub enabled: bool,
    #[serde(default)]
    pub sessions: Vec<Session>,
    /// Why an enabled route could not walk the stacks, e.g. `main_thread_timeout`.
    #[serde(default)]
    pub error: Option<String>,
}

/// One screen stack, root screen first and the top screen last.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    #[serde(default)]
    pub screens: Vec<Screen>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Screen {
    pub id: String,
    pub screen_class: String,
    pub top: bool,
    #[serde(default)]
    pub marker: Option<String>,
    /// Absent when the app has not recorded a template for this screen.
    #[serde(default)]
    pub template: Option<Template>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub loading: Option<bool>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub search_hint: Option<String>,
    #[serde(default)]
    pub initial_search_text: Option<String>,
    #[serde(default)]
    pub header_actions: Vec<Action>,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub action_strips: Vec<ActionStrip>,
    #[serde(default)]
    pub tabs: Vec<Tab>,
    /// The template under a tab template's active tab.
    #[serde(default)]
    pub tab_content: Option<Box<Template>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default)]
    pub has_image: bool,
    /// Checked state; absent when the row has no toggle.
    #[serde(default)]
    pub toggle: Option<bool>,
    #[serde(default)]
    pub browsable: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub has_icon: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionStrip {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tab {
    pub id: String,
    pub content_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub has_icon: bool,
    #[serde(default)]
    pub active: bool,
}

fn yes() -> bool {
    true
}

/// What a route's answer came to. An absent route and a disabled one are different: the first
/// is an app without the SDK (or without the debug route), the second an app that has it and
/// hasn't enabled templates.
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    /// No provider claims the authority, or it answered `Result: null`.
    Absent,
    /// The route answered `enabled: false`.
    Disabled(Document),
    /// The route answered with a snapshot.
    Enabled(Document),
    /// The output isn't a bundle this module reads, and why.
    Malformed(String),
}

/// Reads `content call`'s output: `Result: Bundle[{result=<json>}]`.
pub fn parse(output: &str) -> Read {
    let Some(start) = output.find("result=") else {
        // No bundle: a missing provider's error, or `Result: null` (the provider exists but
        // doesn't answer the method). Only here, so a document's own text can't read as either.
        let lower = output.to_ascii_lowercase();
        let missing = lower.contains("could not find provider") || lower.contains("unknown authority");
        return if missing || output.trim().eq_ignore_ascii_case("result: null") {
            Read::Absent
        } else {
            Read::Malformed("no result= in the output".into())
        };
    };
    let Some(end) = output.rfind("}]").filter(|e| *e >= start) else {
        return Read::Malformed("the bundle isn't closed".into());
    };
    match serde_json::from_str::<Document>(&output[start + "result=".len()..end]) {
        Err(e) => Read::Malformed(format!("the document isn't readable: {e}")),
        Ok(d) if d.schema_version != SCHEMA_VERSION => {
            Read::Malformed(format!("schemaVersion {} isn't {SCHEMA_VERSION}", d.schema_version))
        }
        Ok(d) if d.enabled => Read::Enabled(d),
        Ok(d) => Read::Disabled(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../testdata/car-templates/fixture-list-bundle.txt");

    #[test]
    fn command_names_user_authority_and_method() {
        assert_eq!(
            command(0, "dev.x.fixture").as_deref(),
            Some("content call --user 0 --uri content://dev.x.fixture.automobile.carapptemplates --method snapshot")
        );
        assert_eq!(command(0, "a; rm -rf /"), None);
        assert_eq!(command(0, ""), None);
        assert_eq!(command(0, "nodots"), None);
    }

    #[test]
    fn fixture_parses_into_its_two_screens() {
        let Read::Enabled(d) = parse(FIXTURE) else {
            panic!("fixture should be enabled");
        };
        assert_eq!(d.schema_version, 1);
        assert_eq!(d.error, None);
        assert_eq!(d.sessions.len(), 1);
        let s = &d.sessions[0];
        assert_eq!(s.id, "session0");
        assert_eq!(s.screens.len(), 2);
        let (menu, list) = (&s.screens[0], &s.screens[1]);
        assert!(!menu.top && list.top);
        assert!(menu.screen_class.ends_with("car.TemplateMenuScreen"));
        assert!(list.screen_class.ends_with("car.ListScreen"));
        let Some(m) = &menu.template else {
            panic!("menu template");
        };
        assert_eq!(m.kind, "ListTemplate");
        assert_eq!(m.title.as_deref(), Some("AutoMobile Templates"));
        assert_eq!(m.items.len(), 5);
        assert_eq!(m.items[4].title.as_deref(), Some("List 30"));
        assert_eq!(m.items[0].texts, ["Six fixed rows"]);
        let Some(l) = &list.template else {
            panic!("list template");
        };
        assert_eq!(l.title.as_deref(), Some("List template"));
        assert_eq!(l.items.len(), 6);
        assert_eq!(l.items[5].title.as_deref(), Some("List row 6"));
        assert!(l.items.iter().all(|i| i.kind == "row" && i.enabled && !i.browsable));
        assert_eq!(l.header_actions.len(), 1);
        assert_eq!(l.header_actions[0].kind, "back");
        assert!(l.header_actions[0].enabled && !l.header_actions[0].has_icon);
        assert!(l.actions.is_empty() && l.action_strips.is_empty() && l.tabs.is_empty());
    }

    #[test]
    fn absent_route_is_not_a_disabled_one() {
        let missing = "Error: java.lang.IllegalArgumentException: Could not find provider: content://x.automobile.carapptemplates";
        assert_eq!(parse(missing), Read::Absent);
        assert_eq!(parse("Result: null\n"), Read::Absent);
        let off = r#"Result: Bundle[{result={"schemaVersion":1,"enabled":false,"sessions":[]}}]"#;
        let Read::Disabled(d) = parse(off) else {
            panic!("disabled");
        };
        assert!(!d.enabled && d.sessions.is_empty());
    }

    #[test]
    fn a_document_naming_a_missing_provider_is_still_a_snapshot() {
        let doc = r#"Result: Bundle[{result={"schemaVersion":1,"enabled":true,"sessions":[{"id":"s","screens":[{"id":"s/0","screenClass":"C","top":true,"marker":"Could not find provider"}]}]}}]"#;
        assert!(matches!(parse(doc), Read::Enabled(_)));
    }

    #[test]
    fn malformed_bundles_each_say_why() {
        for bad in [
            "",
            "garbage",
            "Result: Bundle[{result={\"schemaVersion\":1,\"enabled\":true",
            "Result: Bundle[{result={not json}}]",
            r#"Result: Bundle[{result={"schemaVersion":1}}]"#,
            r#"Result: Bundle[{result={"schemaVersion":2,"enabled":true,"sessions":[]}}]"#,
        ] {
            assert!(matches!(parse(bad), Read::Malformed(_)), "{bad:?}");
        }
    }

    #[test]
    fn tab_content_toggle_error_and_defaults() {
        let doc = r#"Result: Bundle[{result={"schemaVersion":1,"enabled":true,"error":"main_thread_timeout","sessions":[{"id":"s","screens":[{"id":"s/0","screenClass":"C","top":true,"marker":"m","template":{"id":"t","type":"TabTemplate","tabs":[{"id":"t/0","contentId":"c","active":true}],"tabContent":{"id":"c","type":"ListTemplate","items":[{"id":"i","kind":"row","toggle":false,"enabled":false}],"actionStrips":[{"id":"a","role":"main","actions":[{"id":"x","type":"custom","title":"Go"}]}]}}}]}]}}]"#;
        let Read::Enabled(d) = parse(doc) else {
            panic!("enabled");
        };
        assert_eq!(d.error.as_deref(), Some("main_thread_timeout"));
        let scr = &d.sessions[0].screens[0];
        assert_eq!(scr.marker.as_deref(), Some("m"));
        let Some(t) = &scr.template else {
            panic!("template");
        };
        assert!(t.tabs[0].active && !t.tabs[0].has_icon);
        let Some(c) = &t.tab_content else {
            panic!("tab content");
        };
        assert_eq!(c.items[0].toggle, Some(false));
        assert!(!c.items[0].enabled);
        assert_eq!(c.action_strips[0].actions[0].title.as_deref(), Some("Go"));
        assert!(c.action_strips[0].actions[0].enabled);
    }

    #[test]
    fn screen_without_a_template_reads_as_none() {
        let doc = r#"Result: Bundle[{result={"schemaVersion":1,"enabled":true,"sessions":[{"id":"s","screens":[{"id":"s/0","screenClass":"C","top":true}]}]}}]"#;
        let Read::Enabled(d) = parse(doc) else {
            panic!("enabled");
        };
        assert!(d.sessions[0].screens[0].template.is_none());
    }
}
