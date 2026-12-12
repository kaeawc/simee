//! The apps Android Auto has bound while a phone projects (#3579, part of #2523), read from
//! `dumpsys activity services`. Pure: the dump is split into ServiceRecord blocks and the services
//! a `com.google.android.projection.gearhead[:suffix]` client holds bound are kept as
//! (package, user) pairs. The device read is `sim-android`'s.

use std::collections::BTreeSet;

/// Android Auto's package.
pub const ANDROID_AUTO_PACKAGE: &str = "com.google.android.projection.gearhead";

/// An app whose service Android Auto has bound, and the Android user it runs as.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProjectedCarApp {
    pub package: String,
    pub user: u32,
}

/// The section headers of `dumpsys activity services` (AOSP `ActiveServices.dumpLocked`). A block
/// ends only at one of these, an unindented line or the next record, never at a low-indent field
/// inside the record: API 36 prints ` startCommandResult=N` at indent 1, before `Bindings:`.
fn is_section_header(line: &str) -> bool {
    if line.starts_with(|c: char| !c.is_whitespace()) {
        return true;
    }
    let Some(name) = line.trim_start().strip_suffix(':') else {
        return false;
    };
    matches!(name, "Pending services" | "Restarting services" | "Destroying services" | "Connection bindings to services")
        || name
            .strip_prefix("User ")
            .and_then(|rest| rest.strip_suffix(" active services"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `* ServiceRecord{<hash> u<user> <package>/<class>[ c:<client>]}`: the user and package.
fn record_header(line: &str) -> Option<(u32, &str)> {
    let rest = line.trim_start().strip_prefix("* ServiceRecord{")?;
    let (hash, rest) = rest.split_once(' ')?;
    if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rest = rest.strip_prefix('u')?;
    let (user, rest) = rest.split_once(' ')?;
    let (package, class) = rest.split_once('/')?;
    let class = class.split([' ', '}']).next()?;
    let valid = !package.is_empty() && package.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
    (valid && !class.is_empty() && rest.contains('}')).then_some(())?;
    Some((user.parse().ok()?, package))
}

/// A `package` name Android accepts: two or more dot-separated segments, each starting with a
/// letter.
fn is_package_name(name: &str) -> bool {
    let mut segments = 0;
    for segment in name.split('.') {
        let mut bytes = segment.bytes();
        if !bytes.next().is_some_and(|b| b.is_ascii_alphabetic()) || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// Whether a line names a live binding client in Android Auto's process: `AppBindRecord{h
/// ProcessRecord{h <pid>:com.google.android.projection.gearhead[:suffix]/...`. The header's
/// `c:<package>` is only the last start or bind caller, so it never counts on its own.
fn is_android_auto_client(line: &str) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find("AppBindRecord{") {
        rest = &rest[at + "AppBindRecord{".len()..];
        let Some(after) = rest.split_once("ProcessRecord{").map(|(_, after)| after).and_then(|a| a.split_once(' ').map(|(_, r)| r)) else {
            continue;
        };
        // `<pid>:<package>[:suffix]/<uid>}`
        let Some((pid, name)) = after.split_once(':') else {
            continue;
        };
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(tail) = name.strip_prefix(ANDROID_AUTO_PACKAGE) else {
            continue;
        };
        let tail = match tail.strip_prefix(':') {
            Some(suffix) => {
                let end = suffix.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')).unwrap_or(suffix.len());
                if end == 0 {
                    continue;
                }
                &suffix[end..]
            }
            None => tail,
        };
        if tail.starts_with('/') {
            return true;
        }
    }
    false
}

/// The apps outside Android Auto with a live Android Auto binding in `dump`, once per package and
/// user, ordered by package then user. The bind intent names no `CarAppService` action, so a Car
/// App Library app isn't told apart here: Android Auto also binds Maps, media and Play services.
pub fn parse_projected_car_apps(dump: &str) -> Vec<ProjectedCarApp> {
    let mut found = BTreeSet::new();
    // The current block's package, user and whether a client of Android Auto was seen in it.
    let mut current: Option<(u32, &str, bool)> = None;
    let mut flush = |block: Option<(u32, &str, bool)>| {
        if let Some((user, package, true)) = block
            && package != ANDROID_AUTO_PACKAGE
            && is_package_name(package)
        {
            found.insert(ProjectedCarApp { package: package.to_owned(), user });
        }
    };
    for line in dump.lines() {
        if let Some((user, package)) = record_header(line) {
            flush(current.take());
            current = Some((user, package, false));
        } else if is_section_header(line) {
            flush(current.take());
        } else if let Some(block) = current.as_mut()
            && !block.2
        {
            block.2 = is_android_auto_client(line);
        }
    }
    flush(current);
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    const FIXTURE_APP: &str = "dev.jasonpearson.automobile.automotivefixture";

    fn capture(name: &str) -> String {
        let path = format!("{}/testdata/car-projection/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn one_bound() -> &'static str {
        static DUMP: OnceLock<String> = OnceLock::new();
        DUMP.get_or_init(|| capture("services-one-bound.txt"))
    }

    fn none_bound() -> &'static str {
        static DUMP: OnceLock<String> = OnceLock::new();
        DUMP.get_or_init(|| capture("services-none-bound.txt"))
    }

    fn app(package: &str, user: u32) -> ProjectedCarApp {
        ProjectedCarApp { package: package.to_owned(), user }
    }

    fn record(user: u32, package: &str, client: &str) -> String {
        format!(
            "  * ServiceRecord{{abc123 u{user} {package}/.Svc c:{ANDROID_AUTO_PACKAGE}}}\n    \
             Bindings:\n    * IntentBindRecord{{1}}:\n      \
             * Client AppBindRecord{{9f ProcessRecord{{7a 4242:{client}/u0a135}}}}\n"
        )
    }

    #[test]
    fn car_projection_one_bound_capture_gives_the_fixture_app_among_its_candidates() {
        // Android Auto also binds Play, Maps, media and search services; telling a Car App Library
        // app apart takes the per-package template route read, which isn't this module's.
        let apps = parse_projected_car_apps(one_bound());
        assert_eq!(
            apps.iter().map(|a| a.package.as_str()).collect::<Vec<_>>(),
            [
                "com.android.vending",
                "com.google.android.apps.maps",
                "com.google.android.apps.youtube.music",
                "com.google.android.gms",
                "com.google.android.googlequicksearchbox",
                FIXTURE_APP,
            ]
        );
        assert!(apps.contains(&app(FIXTURE_APP, 0)));
        assert!(apps.iter().all(|a| a.user == 0));
    }

    #[test]
    fn car_projection_none_bound_capture_gives_none() {
        assert!(parse_projected_car_apps(none_bound()).is_empty());
    }

    #[test]
    fn car_projection_suffixed_gearhead_client_counts() {
        let dump = format!("  User 0 active services:\n{}", record(0, "com.example.nav", &format!("{ANDROID_AUTO_PACKAGE}:projection")));
        assert_eq!(parse_projected_car_apps(&dump), vec![app("com.example.nav", 0)]);
        let plain = format!("  User 0 active services:\n{}", record(0, "com.example.nav", ANDROID_AUTO_PACKAGE));
        assert_eq!(parse_projected_car_apps(&plain), vec![app("com.example.nav", 0)]);
    }

    #[test]
    fn car_projection_header_caller_alone_does_not_count() {
        let dump = format!(
            "  * ServiceRecord{{abc u0 com.example.nav/.Svc c:{ANDROID_AUTO_PACKAGE}}}\n    \
             Bindings:\n      * Client AppBindRecord{{9f ProcessRecord{{7a 1:com.other/u0a1}}}}\n"
        );
        assert!(parse_projected_car_apps(&dump).is_empty());
    }

    #[test]
    fn car_projection_other_process_with_gearhead_prefix_does_not_count() {
        let dump = record(0, "com.example.nav", &format!("{ANDROID_AUTO_PACKAGE}x"));
        assert!(parse_projected_car_apps(&dump).is_empty());
    }

    #[test]
    fn car_projection_android_auto_own_services_are_not_apps() {
        let dump = record(0, ANDROID_AUTO_PACKAGE, ANDROID_AUTO_PACKAGE);
        assert!(parse_projected_car_apps(&dump).is_empty());
    }

    #[test]
    fn car_projection_each_package_and_user_once_in_order() {
        let mut dump = String::from("  User 0 active services:\n");
        for (user, package) in [(10, "com.b.app"), (0, "com.b.app"), (0, "com.a.app"), (0, "com.b.app")] {
            dump.push_str(&record(user, package, ANDROID_AUTO_PACKAGE));
        }
        assert_eq!(parse_projected_car_apps(&dump), vec![app("com.a.app", 0), app("com.b.app", 0), app("com.b.app", 10)]);
    }

    #[test]
    fn car_projection_block_ends_at_section_header_not_low_indent_field() {
        // ` startCommandResult=1` is indented once and stays inside the record.
        let inside = format!(
            "  * ServiceRecord{{abc u0 com.example.nav/.Svc}}\n startCommandResult=1\n    \
             * Client AppBindRecord{{9f ProcessRecord{{7a 1:{ANDROID_AUTO_PACKAGE}/u0a1}}}}\n"
        );
        assert_eq!(parse_projected_car_apps(&inside), vec![app("com.example.nav", 0)]);
        for header in ["  Pending services:", "Active foreground apps - user 0:"] {
            let after = format!(
                "  * ServiceRecord{{abc u0 com.example.nav/.Svc}}\n{header}\n    \
                 * Client AppBindRecord{{9f ProcessRecord{{7a 1:{ANDROID_AUTO_PACKAGE}/u0a1}}}}\n"
            );
            assert!(parse_projected_car_apps(&after).is_empty(), "{header}");
        }
    }

    #[test]
    fn car_projection_crlf_and_invalid_package_names() {
        let dump = record(0, "com.example.nav", ANDROID_AUTO_PACKAGE).replace('\n', "\r\n");
        assert_eq!(parse_projected_car_apps(&dump), vec![app("com.example.nav", 0)]);
        assert!(parse_projected_car_apps(&record(0, "nodots", ANDROID_AUTO_PACKAGE)).is_empty());
        assert!(parse_projected_car_apps("").is_empty());
    }
}
